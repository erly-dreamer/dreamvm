//! Signal folds, suspension and host link and monitor commits.

use crate::process_kernel::*;

#[cfg(feature = "beam")]
#[allow(
    clippy::large_enum_variant,
    reason = "an unaccepted delivery returns its original preallocated carrier for off-loan retirement"
)]
enum LiteralReleaseTargetAttempt {
    Accepted,
    Retry(
        (
            dreamvm_term::ResidentLiteralArea,
            dreamvm_process::RuntimeLiteralReleaseKind,
            dreamvm_process::LiteralReleaseCompletionReceipt,
        ),
    ),
    Delivery(dreamvm_process::PreparedResidentSignalDelivery),
    Incident(crate::host_attachment::HostPanic),
}

#[cfg(feature = "beam")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SelectedSignalDrainOutcome {
    Drained,
    Retry,
    BudgetYield,
    Terminated,
}

#[cfg(feature = "beam")]
enum MessageQueueDataConversionCopyOutcome {
    Committed,
    Finished,
    BudgetYield,
    Retry,
}

#[cfg(feature = "beam")]
#[allow(
    clippy::large_enum_variant,
    reason = "NeedsInventory returns the exact prepared conversion to its original growth consumer without allocation"
)]
enum MessageQueueDataConversionCopyFailure {
    Retry,
    NeedsInventory(dreamvm_gc::PreparedProcessSameOwnerMessageConversion),
    Rejected(dreamvm_term::RegionSetTermBuildRejection),
}

#[cfg(feature = "beam")]
impl From<dreamvm_process::InboxMessageConversionPrepareError>
    for MessageQueueDataConversionCopyFailure
{
    fn from(error: dreamvm_process::InboxMessageConversionPrepareError) -> Self {
        use dreamvm_process::InboxMessageConversionPrepareError as Error;
        use dreamvm_term::RegionSetTermBuildRejection as Rejection;
        match error {
            Error::StaleSource | Error::Allocation => Self::Retry,
            Error::CapacityOverflow => Self::Rejected(Rejection::Capacity),
            Error::InvalidFragmentSpan => Self::Rejected(Rejection::OwnerStorageInvariant),
        }
    }
}

impl ProcessKernel {
    #[cfg(all(feature = "beam", not(feature = "fault-inject")))]
    pub(crate) fn finish_ordinary_beam_signal_service(
        &mut self,
        pid: &DreamPid,
        progress: &mut bool,
    ) -> Result<Option<u32>, ResidentSeatError> {
        self.residents
            .finish_ordinary_beam_signal_service(&self.state, pid, progress)
    }

    #[cfg(feature = "beam")]
    #[allow(
        clippy::result_large_err,
        reason = "inventory growth returns the original prepared conversion through the same move-only retry result"
    )]
    fn copy_message_queue_data_conversion_candidate(
        &mut self,
        pid: &DreamPid,
        candidate: dreamvm_process::InboxMessageConversionCandidate,
    ) -> MessageQueueDataConversionCopyOutcome {
        if self.gc_source_is_frozen(pid) || self.resident_encode_fenced(pid) != Some(false) {
            return MessageQueueDataConversionCopyOutcome::Retry;
        }
        let term_lease = self.state.term_domain_lease();
        let Ok(Some(mut lease)) = self.residents.lease_pid(pid) else {
            return MessageQueueDataConversionCopyOutcome::Retry;
        };
        let attempted = lease.with_exact_resident(|mut resident, mut heap_scope| {
            let process = resident.process_mut();
            let Some(mut carrier) =
                process.prepare_message_queue_data_conversion_candidate(candidate)
            else {
                return Err(MessageQueueDataConversionCopyFailure::Retry);
            };
            let payload = carrier.source_payload();
            let label = carrier.source_label();
            let copy = heap_scope.with_prepared_same_owner_message_conversion(
                term_lease,
                payload,
                label,
                |attempt| match attempt {
                    dreamvm_gc::ProcessSameOwnerMessageConversionAttempt::Fit(loan) => {
                        let prepared = carrier
                            .prepare_copy_commit(
                                loan.fragment_words(),
                                loan.requires_fragment_slot(),
                            )
                            .map_err(MessageQueueDataConversionCopyFailure::from)?;
                        let built = loan
                            .commit()
                            .map_err(MessageQueueDataConversionCopyFailure::Rejected)?;
                        Ok((built, prepared))
                    }
                    dreamvm_gc::ProcessSameOwnerMessageConversionAttempt::NeedsInventory(
                        pending,
                    ) => Err(MessageQueueDataConversionCopyFailure::NeedsInventory(
                        pending,
                    )),
                },
            );
            let (built, prepared) =
                copy.map_err(MessageQueueDataConversionCopyFailure::Rejected)??;
            let copied_semantic_words = built.fragment_words();
            let (cohort, fragment_span) = built
                .into_cohort_and_fragment_span()
                .unwrap_or_else(|_| panic!("message conversion build returns its output cohort"));
            let expected = usize::from(label.is_some()) + 1;
            assert_eq!(cohort.len(), expected);
            let mut roots = [heap_scope.nil(); 2];
            let mut outputs = cohort.into_values();
            for (index, mut output) in outputs.by_ref().enumerate() {
                assert!(index < expected);
                let _literal_area_admissions = output.take_literal_area_admission_custody();
                output.publish_into(&mut roots[index]);
            }
            carrier.commit_copy(roots[0], label.map(|_| roots[1]), fragment_span, prepared);
            let step = process
                .commit_message_queue_data_conversion_candidate(candidate, copied_semantic_words);
            drop(outputs);
            Ok(step)
        });
        lease
            .restore_origin()
            .expect("queue conversion restores its exact process owner");
        let attempted = match attempted {
            Ok(step) => Ok(Some((step, false))),
            Err(MessageQueueDataConversionCopyFailure::NeedsInventory(pending)) => {
                self.grow_message_queue_data_conversion(pid, candidate, pending)
            }
            Err(MessageQueueDataConversionCopyFailure::Rejected(error)) => Err(error),
            Err(MessageQueueDataConversionCopyFailure::Retry) => Ok(None),
        };
        let attempted = match attempted {
            Ok(attempted) => attempted,
            Err(
                dreamvm_term::RegionSetTermBuildRejection::Allocation
                | dreamvm_term::RegionSetTermBuildRejection::EncodeFenced,
            ) => {
                return MessageQueueDataConversionCopyOutcome::Retry;
            }
            Err(_) => {
                // This source cannot become copyable by retrying. Select the
                // existing process terminal only after restoring its lease.
                self.retain_selected_signal_exit_for_scheduler(pid, ExitReason::SystemLimit);
                return MessageQueueDataConversionCopyOutcome::Retry;
            }
        };
        if attempted.as_ref().is_some_and(|(_, incident)| *incident) {
            self.retain_selected_signal_exit_for_scheduler(pid, ExitReason::SystemLimit);
            return MessageQueueDataConversionCopyOutcome::Retry;
        }
        match attempted.map(|(step, _)| step) {
            Some(dreamvm_process::MessageQueueDataConversionStep::Finished) => {
                MessageQueueDataConversionCopyOutcome::Finished
            }
            Some(dreamvm_process::MessageQueueDataConversionStep::BudgetYield) => {
                MessageQueueDataConversionCopyOutcome::BudgetYield
            }
            Some(dreamvm_process::MessageQueueDataConversionStep::Advanced) => {
                MessageQueueDataConversionCopyOutcome::Committed
            }
            Some(dreamvm_process::MessageQueueDataConversionStep::Copy { .. })
            | Some(dreamvm_process::MessageQueueDataConversionStep::Retry)
            | None => MessageQueueDataConversionCopyOutcome::Retry,
        }
    }

    /// Admit complete roots only after the original nonmoving copy misses.
    #[cfg(feature = "beam")]
    fn grow_message_queue_data_conversion(
        &mut self,
        pid: &DreamPid,
        candidate: dreamvm_process::InboxMessageConversionCandidate,
        pending: dreamvm_gc::PreparedProcessSameOwnerMessageConversion,
    ) -> Result<
        Option<(dreamvm_process::MessageQueueDataConversionStep, bool)>,
        dreamvm_term::RegionSetTermBuildRejection,
    > {
        let Some(kind) = self.resident_execution_kind(pid) else {
            return Ok(None);
        };
        match kind {
            ResidentExecutionKind::Beam | ResidentExecutionKind::Taskless => {
                let Ok((state, residents, absence)) = self.split_resident_gc_owner(pid) else {
                    return Ok(None);
                };
                let Ok(Some(mut lease)) = residents.lease_pid(pid) else {
                    return Ok(None);
                };
                let term_lease = state.term_domain_lease();
                let result = match kind {
                    ResidentExecutionKind::Beam => lease
                        .with_active_beam(|scope| {
                            let (task, mut heap, store, mut resident) = scope.into_parts();
                            let (x_extent, y_extent) =
                                task.interp.suspended_execution_root_extents();
                            let plan = RootCountPlan::running(
                                resident.process(),
                                &task.interp,
                                x_extent,
                                y_extent,
                                task.parked_apply_task(),
                            );
                            let authorities = BeamResidentRootAuthorities {
                                state: state.gc_root_authorities(),
                                store,
                            };
                            let mut task_roots = task.split_gc_roots();
                            let scope = RootScope::split_running(
                                resident.process_mut(),
                                &mut task_roots,
                                TaskNativeOwnerAuthority { absence },
                                x_extent,
                                y_extent,
                                authorities,
                            );
                            RunningRootInventory::new(scope, plan)
                                .install_message_queue_data_conversion(
                                    &mut heap, term_lease, candidate, pending,
                                )
                        })
                        .unwrap_or(Ok(None)),
                    ResidentExecutionKind::Taskless => lease
                        .with_taskless_gc_scope(|process, mut heap, store| {
                            let plan = RootCountPlan::taskless(process);
                            let authorities = TasklessResidentRootAuthorities {
                                state: state.gc_root_authorities(),
                                store,
                            };
                            let scope = RootScope::split_taskless(
                                process,
                                authorities,
                                TasklessNativeOwnerAuthority { absence },
                            );
                            RunningRootInventory::new(scope, plan)
                                .install_message_queue_data_conversion(
                                    &mut heap, term_lease, candidate, pending,
                                )
                        })
                        .unwrap_or(Ok(None)),
                    _ => unreachable!("this lease retains its selected root authority"),
                };
                lease
                    .restore_origin()
                    .expect("queue copy restores its original home");
                result
            }
            ResidentExecutionKind::RustHost => {
                let Some((directory, key)) = self.host_attachments.active_identity(pid) else {
                    return Ok(None);
                };
                let Ok((state, residents, native_owner)) = self.split_rust_host_gc_owner(
                    pid,
                    directory,
                    crate::host_attachment::RustHostEffectPurpose::Live,
                ) else {
                    return Ok(None);
                };
                let Ok(Some(mut lease)) = residents.lease_pid(pid) else {
                    return Ok(None);
                };
                let term_lease = state.term_domain_lease();
                let result = lease
                    .with_rust_host_gc_scope(key, |process, mut heap, mut store| {
                        let plan = RootCountPlan::rust_host(process);
                        let authorities = RustHostResidentRootAuthorities {
                            state: state.gc_root_authorities(),
                            store: store.reborrow(),
                        };
                        let scope = RootScope::split_rust_host(process, authorities, native_owner);
                        RustHostRootInventory::new(scope, plan)
                            .install_message_queue_data_conversion(
                                &mut heap, term_lease, candidate, pending,
                            )
                    })
                    .unwrap_or(Ok(None));
                lease
                    .restore_origin()
                    .expect("queue copy restores its original host");
                result
            }
            // A flag-changing Fiber apply retains its settled BEAM Task until
            // this marker retires. An opaque Fiber grants no moving root scope.
            ResidentExecutionKind::Fiber | ResidentExecutionKind::PendingSpawn => Ok(None),
        }
    }

    #[cfg(feature = "beam")]
    fn publish_resident_alias_signal_fold_with_marker_scan(
        &mut self,
        pid: &DreamPid,
        request: ResidentSignalFoldRequest,
        priority: bool,
        from: dreamvm_resources::SelectedMessageFrom,
    ) -> Result<Option<u64>, ()> {
        let receive_vm = self.vm_registries.clone();
        let Some(mut lease) = self.residents.lease_pid(pid).map_err(|_| ())? else {
            return Err(());
        };
        let result = lease.with_exact_resident(|mut resident, mut heap_scope| {
            let process = resident.process_mut();
            let routes = prepare_selected_receive_trace_routes(receive_vm.as_deref(), process)?;
            if heap_scope.is_encode_fenced()
                || process.resident_signal_fold_has_owned_source(request)
            {
                process.defer_alias_signal_fold_message(request, priority, from, routes)?;
                return Ok(None);
            }

            let message = process.resident_signal_fold_alias_message_word(request)?;
            let mut publication = process
                .reserve_resident_signal_fold_message_publication(request, priority, None)?;
            if priority {
                let observed = heap_scope.with_term_ref(message, |term| {
                    term.visit_internal_refs(|reference| {
                        publication.observe_priority_marker_reference(reference);
                    })
                });
                if !matches!(observed, Ok(Ok(()))) {
                    let _ = process.cancel_resident_signal_fold_publication(publication);
                    return Err(());
                }
            }

            let bookmark = publication.selected_message_bookmark();
            let priority_insert_count_units =
                process.publish_resident_signal_fold(request, publication, message);
            if !routes.is_empty() {
                process.install_selected_receive_trace_holder(
                    dreamvm_process::SelectedPendingReceiveTrace {
                        bookmark,
                        from,
                        routes,
                        message_source: None,
                        batch_prepared: false,
                    },
                );
            }
            Ok(Some(priority_insert_count_units))
        });
        lease
            .restore_origin()
            .expect("the alias signal fold restores its exact resident");
        result
    }

    pub(crate) fn resident_encode_fenced(&self, pid: &DreamPid) -> Option<bool> {
        self.residents
            .process_heap_is_encode_fenced(pid)
            .ok()
            .flatten()
    }

    /// Finish the same Taskless release through its retained Major/Copy phase.
    #[cfg(feature = "beam")]
    pub(crate) fn complete_taskless_persistent_literal_release(
        &mut self,
        pid: &DreamPid,
        mut ports: Option<&mut dreamvm_port::PortTable>,
    ) -> Result<bool, ()> {
        use dreamvm_process::PersistentLiteralReleaseNativePhase as Phase;
        if self.has_pending_gc_purpose(pid) {
            let owns_release = self.with_gc_seat(pid, |seat| {
                matches!(seat.as_ref().and_then(|seat| seat[0].as_ref()),
                    Some(crate::run_loop::PendingGc::SystemTask(pending))
                    if matches!(pending.purpose, crate::run_loop::PendingSystemTaskGcPurpose::NativeLiteralRelease))
            }).unwrap_or(false);
            if !owns_release {
                return Err(());
            }
            match self.advance_taskless_system_gc(pid, ports.as_deref_mut(), true) {
                Ok(()) => {}
                Err(SelectedSystemTaskService::Contained(incident)) => {
                    self.exit_process_with_contained_incident(
                        pid,
                        ExitReason::SystemLimit,
                        incident,
                    );
                    return Err(());
                }
                Err(_) => return Err(()),
            }
        }

        let (state, residents, absence) = self.split_resident_gc_owner(pid).map_err(|_| ())?;
        let Some(mut lease) = residents.lease_pid(pid).map_err(|_| ())? else {
            return Ok(false);
        };
        if !lease
            .process_mut()
            .advance_persistent_literal_release_dependency(None)
        {
            lease
                .restore_origin()
                .expect("native release readiness restores membership");
            return Ok(false);
        }
        let term_lease = state.term_domain_lease();
        let attempted =
            lease.with_taskless_literal_release_scope( |process, mut heap, mut store| {
                if matches!(
                    process.status,
                    ProcessStatus::Exiting(_) | ProcessStatus::Exited
                ) || process.has_deferred_message_builders()
                    || !process.advance_persistent_literal_release_dependency(None)
                {
                    return (false, None, None, false, false);
                }
                // This clone cannot be a final user owner: the same accepted front
                // retains its original source throughout every fallible operation.
                let source = process.ready_persistent_literal_release().unwrap().clone();
                let phase = process.persistent_literal_release_native_phase().unwrap();
                if phase == Phase::Major {
                    let has_following_entry =
                        process.persistent_literal_release_has_following_entry();
                    process.begin_persistent_literal_release_semantic_slice(has_following_entry);
                    let Some(scan) = process.persistent_literal_release_scan_state() else {
                        return (false, None, None, false, false);
                    };
                    // Unread messages retain Message copy semantics. A refused
                    // later edge can still publish an earlier safe prefix, so
                    // keep this same Major front until the whole pass succeeds.
                    let mut count = 0usize;
                    process
                        .inbox
                        .visit_message_root_cohorts(|_, _, _, _, _| count += 1);
                    let mut messages = Vec::new();
                    if messages.try_reserve_exact(count).is_err() {
                        return (false, None, None, false, false);
                    }
                    process.inbox.visit_message_root_cohorts(
                        |lane, ordinal, payload, label, fragment_words| {
                            messages.push((lane, ordinal, payload, label, fragment_words));
                        },
                    );
                    let plan = RootCountPlan::taskless(process);
                    let authorities = TasklessResidentRootAuthorities {
                        state: state.gc_root_authorities(),
                        store: store.reborrow(),
                    };
                    let scope = RootScope::split_taskless(
                        process, authorities, TasklessNativeOwnerAuthority { absence: absence.reborrow() },
                    );
                    let inventory = RunningRootInventory::new(scope, plan);
                    let zero_roots = std::cell::RefCell::new(None::<crate::root_inventory::RetainedZeroRoots<'_>>);
                    let unread = heap.copy_retired_literal_area_messages(
                        term_lease,
                        &source,
                        scan.partial,
                        scan.budget,
                        || {
                            zero_roots.borrow_mut().as_mut()
                                .expect("CLA retains the original Inbox reservation authority")
                                .try_reserve_literal_release_fragment_slot()
                                .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)
                        },
                        |admission| {
                            let inventory = inventory.admit_literal_messages(admission)?;
                            let messages = inventory.qualify_retired_literal_message_roots(
                                &mut messages,
                                scan.frontier,
                                scan.cursors,
                            )?;
                            let (roots, zero, post) = inventory.into_process_region_collection_parts();
                            *zero_roots.borrow_mut() = Some(zero);
                            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((
                                roots, post, messages,
                            ))
                        },
                    );
                    drop(zero_roots);
                    match unread {
                        Ok((commit, _resident_references)) => {
                            process.record_persistent_literal_release_message_progress(
                                &commit.message_progress,
                            );
                            if commit.budget_yield {
                                process.finish_persistent_literal_release_semantic_slice();
                                return (
                                    false,
                                    None,
                                    None,
                                    false,
                                    commit.retirement_incident,
                                );
                            }
                            let needs_gc = if let Some(needs_gc) =
                                process.persistent_literal_release_gc_need()
                            {
                                needs_gc
                            } else {
                                let plan = RootCountPlan::taskless(process);
                                let authorities = TasklessResidentRootAuthorities {
                                    state: state.gc_root_authorities(),
                                    store: store.reborrow(),
                                };
                                let scope = RootScope::split_taskless(
                                    process,
                                    authorities,
                                    TasklessNativeOwnerAuthority {
                                        absence: absence.reborrow(),
                                    },
                                );
                                let inventory = RunningRootInventory::new(scope, plan);
                                let need = heap.inspect_retired_literal_area_gc_need(
                                    term_lease,
                                    &source,
                                    |admission| inventory.admit(admission),
                                );
                                let need = match need {
                                    Ok(need) => need,
                                    Err(dreamvm_gc::ProcessRegionCollectionFailure::Inventory(
                                        crate::root_inventory::RootInventoryAdmissionError::Allocation,
                                    ) | dreamvm_gc::ProcessRegionCollectionFailure::Collection(
                                        dreamvm_term::RegionSetCollectionRejection::AllocationFailure,
                                    )) => return (false, None, None, false, false),
                                    Err(failure) => panic!(
                                        "taskless literal release preserves its exact semantic root source: {failure:?}"
                                    ),
                                };
                                debug_assert!(
                                    !need.clear_fvalue,
                                    "taskless execution has no resident exception value"
                                );
                                if need.maximum_semantic_words > 4_000 * 512 {
                                    process.record_persistent_literal_release_gc_need(true, 0);
                                    true
                                } else {
                                let check_reductions =
                                    dreamvm_gc::literal_area_gc_need_check_reductions(
                                        need.semantic_words_scanned,
                                        dreamvm_interp::LatencyPolicy::SLOT_BUDGET as u32,
                                    );
                                if !process.persistent_literal_release_gc_need_fits(check_reductions) {
                                    process.defer_persistent_literal_release_gc_need();
                                    return (false, None, None, false, false);
                                }
                                process.record_persistent_literal_release_gc_need(
                                    need.needs_gc,
                                    check_reductions,
                                );
                                need.needs_gc
                                }
                            };
                            if needs_gc {
                                process.request_gc(dreamvm_process::GcRequest::Major);
                                return (
                                    false,
                                    None,
                                    None,
                                    true,
                                    commit.retirement_incident,
                                );
                            }

                            let plan = RootCountPlan::taskless(process);
                            let authorities = TasklessResidentRootAuthorities {
                                state: state.gc_root_authorities(),
                                store: store.reborrow(),
                            };
                            let scope = RootScope::split_taskless(
                                process,
                                authorities,
                                TasklessNativeOwnerAuthority {
                                    absence: absence.reborrow(),
                                },
                            );
                            let inventory = RunningRootInventory::new(scope, plan);
                            let mut zero_roots = None;
                            let retired = heap.retire_unreferenced_literal_area_bindings(
                                term_lease,
                                &source,
                                |admission| {
                                    let inventory = inventory.admit(admission)?;
                                    let (roots, zero, post) =
                                        inventory.into_process_region_collection_parts();
                                    zero_roots = Some(zero);
                                    Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(
                                        (roots, post),
                                    )
                                },
                            );
                            drop(zero_roots);
                            match retired {
                                Ok(false) => {
                                    return (
                                        true,
                                        Some(
                                            process
                                                .take_ready_persistent_literal_release()
                                                .unwrap(),
                                        ),
                                        None,
                                        false,
                                        commit.retirement_incident,
                                    );
                                }
                                Ok(true) => {
                                    process.request_gc(dreamvm_process::GcRequest::Major);
                                    return (
                                        false,
                                        None,
                                        None,
                                        true,
                                        commit.retirement_incident,
                                    );
                                }
                                Err(
                                    dreamvm_gc::ProcessRegionCollectionFailure::Inventory(
                                        crate::root_inventory::RootInventoryAdmissionError::Allocation,
                                    ) | dreamvm_gc::ProcessRegionCollectionFailure::Collection(
                                        dreamvm_term::RegionSetCollectionRejection::AllocationFailure,
                                    ),
                                ) => return (false, None, None, false, false),
                                Err(failure) => panic!(
                                    "taskless literal binding retirement preserves its complete root owner: {failure:?}"
                                ),
                            }
                        }
                        Err(dreamvm_gc::ProcessRegionCollectionFailure::LiteralMessageCopy(failure)) => {
                            process.record_persistent_literal_release_message_progress(
                                &failure.message_progress,
                            );
                            return (false, None, None, false, failure.failure.retirement_incident);
                        }
                        Err(dreamvm_gc::ProcessRegionCollectionFailure::LiteralMessageReferences {
                            retirement_incident,
                            message_progress,
                            ..
                        }) => {
                            process.record_persistent_literal_release_message_progress(
                                &message_progress,
                            );
                            return (false, None, None, false, retirement_incident);
                        }
                        Err(dreamvm_gc::ProcessRegionCollectionFailure::Inventory(
                            crate::root_inventory::RootInventoryAdmissionError::Allocation,
                        ) | dreamvm_gc::ProcessRegionCollectionFailure::Collection(
                            dreamvm_term::RegionSetCollectionRejection::AllocationFailure,
                        )) => return (false, None, None, false, false),
                        Err(failure) => panic!(
                            "taskless unread release preserves its original complete root owner: {failure:?}"
                        ),
                    }
                }
                let Phase::Copy { max_heap_reported } = phase else {
                    unreachable!()
                };
                let flags = &process.flags;
                let policy = dreamvm_gc::ProcessRegionMaxHeapPolicy {
                    limit: flags.max_heap_size,
                    kill: flags.max_heap_size_kill,
                    include_shared_binaries: flags.max_heap_size_include_shared_binaries,
                    off_heap_mailbox: process.message_queue_data_off_heap(),
                    check_minor_before_full: false,
                };
                let Ok(allocation) =
                    heap.prepare_retired_literal_area_allocation(&source, policy)
                else {
                    return (false, None, None, false, false);
                };
                let exceeded = allocation.total_words > allocation.limit;
                let report = (exceeded && !max_heap_reported).then_some((
                    allocation.total_words,
                    allocation.limit,
                    flags.max_heap_size_error_logger,
                    allocation.kill,
                ));
                if exceeded {
                    process.set_persistent_literal_release_native_phase(Phase::Copy {
                        max_heap_reported: true,
                    });
                    if allocation.kill {
                        process.transition_to_exiting(dreamvm_process::ExitStatusReason {
                            is_normal: false,
                        });
                        return (false, None, report, false, false);
                    }
                }
                let plan = RootCountPlan::taskless(process);
                let authorities = TasklessResidentRootAuthorities {
                    state: state.gc_root_authorities(),
                    store,
                };
                let scope =
                    RootScope::split_taskless(process, authorities, TasklessNativeOwnerAuthority { absence: absence.reborrow() });
                let inventory = RunningRootInventory::new(scope, plan);
                let mut zero_roots = None;
                let copied = heap.copy_retired_literal_area(
                    term_lease,
                    &source,
                    allocation,
                    |admission| {
                        let inventory = inventory.admit(admission)?;
                        let (roots, zero, post) = inventory.into_process_region_collection_parts();
                        zero_roots = Some(zero);
                        Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((roots, post))
                    },
                );
                drop(zero_roots);
                match copied {
                    Ok(commit) => {
                        let semantic_words = usize::try_from(source.original_semantic_words())
                            .expect("a resident literal area's semantic extent fits usize");
                        let live_words = heap
                            .collection_heap_words()
                            .young_words
                            .checked_add(semantic_words)
                            .expect("literal release reduction extent fits usize");
                        let reductions = u32::try_from(dreamvm_gc::gc_cost(live_words, 0))
                            .expect("OTP literal copy reduction cost fits u32");
                        process.reductions =
                            process.reductions.saturating_add(u64::from(reductions));
                        let mut request = process
                            .take_ready_persistent_literal_release()
                            .unwrap();
                        request.set_release_gc_reductions(reductions);
                        (
                            true,
                            Some(request),
                            report,
                            false,
                            commit.retirement_incident,
                        )
                    }
                    Err(
                        dreamvm_gc::ProcessRegionCollectionFailure::Collection(
                            dreamvm_term::RegionSetCollectionRejection::AllocationFailure,
                        )
                        | dreamvm_gc::ProcessRegionCollectionFailure::Inventory(
                            crate::root_inventory::RootInventoryAdmissionError::Allocation,
                        ),
                    ) => (false, None, report, false, false),
                    Err(failure) => panic!(
                        "taskless literal copy preserves the complete mature root owner: {failure:?}"
                    ),
                }
            });
        lease
            .restore_origin()
            .expect("taskless literal release restores exact membership");
        let (completed, request, report, major, incident) = attempted.map_err(|_| ())?;
        if let Some(request) = request {
            if let Some(reductions) = request.release_gc_reductions()
                && let Some(metrics) = self
                    .vm_registries
                    .as_ref()
                    .map(|registries| &registries.runtime_metrics)
            {
                metrics.add_reductions(u64::from(reductions));
            }
            request.completion.complete();
        }
        if incident {
            tracing::error!(target: "dreamvm_sched::rust_host", "literal copy committed after contained owner retirement panic");
        }
        if let Some((total, limit, error_logger, kill)) = report {
            if error_logger {
                tracing::error!(
                    total_heap_words = total,
                    limit_words = limit,
                    kill,
                    "max_heap_size limit reached"
                );
            }
            if kill {
                self.exit_process(pid, ExitReason::Killed);
            }
        }
        if major {
            match self.advance_taskless_system_gc(pid, ports, true) {
                Ok(()) => {}
                Err(SelectedSystemTaskService::Contained(incident)) => {
                    self.exit_process_with_contained_incident(
                        pid,
                        ExitReason::SystemLimit,
                        incident,
                    );
                    return Err(());
                }
                Err(_) => return Err(()),
            }
        }
        if completed { Ok(true) } else { Err(()) }
    }

    /// Advance the original accepted native literal-release front.
    ///
    /// Unread copies use the original complete inventory first. Actual
    /// residual references require one retained Major, followed by Copy under
    /// the same frozen native or Taskless owner.
    #[cfg(all(feature = "beam", test))]
    pub(crate) fn complete_native_persistent_literal_release(
        &mut self,
        pid: &DreamPid,
    ) -> Result<bool, ()> {
        self.complete_native_persistent_literal_release_with_ports(pid, None)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn complete_native_persistent_literal_release_with_ports(
        &mut self,
        pid: &DreamPid,
        ports: Option<&mut dreamvm_port::PortTable>,
    ) -> Result<bool, ()> {
        if self.resident_execution_kind(pid) == Some(ResidentExecutionKind::Taskless) {
            return self.complete_taskless_persistent_literal_release(pid, ports);
        }
        if self.resident_execution_kind(pid) == Some(ResidentExecutionKind::RustHost)
            && self.host_attachments.active_identity(pid).is_some()
        {
            return self.complete_rust_host_persistent_literal_release_with_ports(pid, ports);
        }
        debug_assert_ne!(
            self.resident_execution_kind(pid),
            Some(ResidentExecutionKind::Beam)
        );
        let Some(mut lease) = self.residents.lease_pid(pid).map_err(|_| ())? else {
            return Ok(false);
        };
        let request = lease.with_exact_resident(|mut resident, heap| {
            let process = resident.process_mut();
            if !process.advance_persistent_literal_release_dependency(None) {
                return Ok(None);
            }
            // This execution owner has no complete root capability here.
            // Keep the release front while metadata may name its exact source,
            // then let the owner scope expose the complete roots.
            let source = process
                .ready_persistent_literal_release()
                .expect("the original release remains ready after dependency admission");
            if heap.may_reference_literal_area(source) {
                return Err(());
            }
            Ok(Some(
                process
                    .take_ready_persistent_literal_release()
                    .expect("the same original release remains ready"),
            ))
        });
        lease
            .restore_origin()
            .expect("literal absence restores its exact resident");
        let request = match request {
            Ok(request) => request,
            Err(()) => return Err(()),
        };
        let Some(request) = request else {
            return Ok(false);
        };
        let dreamvm_process::PendingPersistentLiteralRelease {
            source, completion, ..
        } = request;
        drop(source);
        completion.complete();
        Ok(true)
    }

    /// Attempt one original captured target in this scheduler service pass.
    #[cfg(feature = "beam")]
    pub(crate) fn drive_persistent_literal_releases(&mut self) -> bool {
        use dreamvm_process::{
            PreparedLiteralReleaseRoute, RuntimeLiteralReleaseAttempt as Attempt,
            RuntimeLiteralReleaseFanout as Step,
        };
        let Some(queue) = self
            .literal_release_queue
            .as_ref()
            .filter(|queue| queue.has_releases())
            .cloned()
        else {
            return false;
        };
        let owner = std::cell::RefCell::new(self);
        let step = queue.with_next_target(
            || owner.borrow().state.try_snapshot_literal_release_targets(),
            |captured, area, kind, completion, accepted| {
                let mut owner = owner.borrow_mut();
                let route = match owner.state.prepare_literal_release_route(captured) {
                    PreparedLiteralReleaseRoute::Ready(route) => route,
                    PreparedLiteralReleaseRoute::Dead => return Attempt::Dead,
                    PreparedLiteralReleaseRoute::Retry => {
                        return Attempt::Retry(LiteralReleaseTargetAttempt::Retry((
                            area, kind, completion,
                        )));
                    }
                };
                let delivery =
                    match route.prepare_literal_area_release_request(area, kind, completion) {
                        Ok(delivery) => delivery,
                        Err(carrier) => {
                            return Attempt::Retry(LiteralReleaseTargetAttempt::Retry(carrier));
                        }
                    };
                let mut accepted_ingress = false;
                let result = owner.with_resident_owner(|context| {
                    dreamvm_process::commit_prepared_resident_literal_release_with(
                        context,
                        delivery,
                        |_| {
                            accepted();
                            accepted_ingress = true;
                        },
                    )
                });
                match result {
                    Ok(Ok(())) => Attempt::Accepted(LiteralReleaseTargetAttempt::Accepted),
                    Ok(Err(delivery)) => {
                        Attempt::Retry(LiteralReleaseTargetAttempt::Delivery(delivery))
                    }
                    Err(incident) if accepted_ingress => {
                        Attempt::Accepted(LiteralReleaseTargetAttempt::Incident(incident))
                    }
                    Err(incident) => {
                        Attempt::Retry(LiteralReleaseTargetAttempt::Incident(incident))
                    }
                }
            },
        );
        match step {
            Err(_)
            | Ok(Step::Empty)
            | Ok(Step::Waiting)
            | Ok(Step::DeadTarget)
            | Ok(Step::Target(LiteralReleaseTargetAttempt::Accepted)) => {}
            Ok(Step::Complete(area)) => {
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(area)))
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
            Ok(Step::Target(LiteralReleaseTargetAttempt::Incident(incident))) => {
                crate::host_attachment::retire_panic_contained(incident);
            }
            Ok(Step::Target(LiteralReleaseTargetAttempt::Retry(carrier))) => {
                drop(carrier);
            }
            Ok(Step::Target(LiteralReleaseTargetAttempt::Delivery(delivery))) => {
                if let Some(incident) = retire_selected_send_values(delivery) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
        }
        queue.has_releases()
    }

    /// Withdraw the retained relationship at the current HostOp FIFO head.
    #[cfg(feature = "beam")]
    pub(crate) fn take_pending_host_relationship(&mut self) -> Option<HostOp> {
        if let Some(head) = self.pending_selected_host_relationship.as_mut()
            && let Some(trace) = head.1.as_ref()
            && let Some((port, true)) = trace.storage[0].input.as_ref()
        {
            let Some(HostOp::SelectedPortHome(request)) = head.0.as_ref() else {
                return None;
            };
            assert!(&request.port == port, "same original input Port");
            return head.0.take();
        }
        if let Some(head) = self.pending_selected_host_relationship.as_mut()
            && let Some(trace) = head.1.as_ref()
            && trace.storage[0].completion.is_none()
            && let Some((port, target)) = trace.storage[0].connect.as_ref()
        {
            assert!(head.2.is_empty());
            let Some(HostOp::SelectedPortHome(request)) = head.0.as_ref() else {
                return None;
            };
            assert!(&request.port == port);
            let dreamvm_node_substrate::selected_port_home::SelectedPortHomeCall::ConnectAwait {
                prepared,
                ..
            } = &request.call
            else {
                unreachable!("the original connect head retains only its own grant");
            };
            assert!(prepared.port() == port && prepared.target() == target);
            return head.0.take();
        }
        if self
            .pending_selected_host_relationship
            .as_ref()
            .is_some_and(|head| head.1.is_some() || !head.2.is_empty())
        {
            return None;
        }
        self.pending_selected_host_relationship
            .take()
            .map(PendingSelectedHostRelationship::take)
    }

    /// Retain the exact deferred link until its older target prefix settles.
    #[cfg(feature = "beam")]
    pub(crate) fn retain_pending_host_link(&mut self, from: DreamPid, to: DreamPid) {
        assert!(self.pending_selected_host_relationship.is_none());
        self.pending_selected_host_relationship = Some(
            PendingSelectedHostRelationship::from_operation(Some(HostOp::CommitLink { from, to })),
        );
    }

    /// Retain the original monitor operation, including its acknowledgement.
    #[cfg(feature = "beam")]
    pub(crate) fn retain_pending_host_monitor(&mut self, operation: HostOp) {
        assert!(matches!(
            &operation,
            HostOp::Monitor {
                deferred: false,
                ..
            } | HostOp::CommitMonitor { .. }
        ));
        assert!(self.pending_selected_host_relationship.is_none());
        self.pending_selected_host_relationship = Some(
            PendingSelectedHostRelationship::from_operation(Some(operation)),
        );
    }

    /// Retain the exact unlink operation until its migrating target settles.
    #[cfg(feature = "beam")]
    pub(crate) fn retain_pending_host_unlink(
        &mut self,
        from: DreamPid,
        to: DreamPid,
        ack: Option<ProcessEffectAck>,
    ) {
        assert!(self.pending_selected_host_relationship.is_none());
        self.pending_selected_host_relationship = Some(
            PendingSelectedHostRelationship::from_operation(Some(HostOp::Unlink { from, to, ack })),
        );
    }

    /// Settle one selected native relationship HostOp at its original FIFO
    /// position. Preparation refusal retains the whole operation, including
    /// its acknowledgement, ahead of every later trusted or bounded HostOp.
    #[cfg(not(feature = "beam"))]
    pub(crate) fn apply_selected_native_host_relationship(&mut self, op: HostOp) -> Option<HostOp> {
        match op {
            HostOp::Monitor {
                from,
                target,
                ref_,
                deferred,
                ack,
            } => {
                let outcome = if from.local_parts(self.state.identity_domain()).is_none()
                    || !self.resident_is_alive(&from)
                {
                    Err(ProcessEffectError::ProcessGone)
                } else if deferred {
                    match &target {
                        HostMonitorTarget::Pid(pid)
                            if pid.local_parts(self.state.identity_domain()).is_none() =>
                        {
                            Err(ProcessEffectError::RemoteUnsupported)
                        }
                        _ => Ok(ProcessEffectOutcome::Done),
                    }
                } else if matches!(&target, HostMonitorTarget::Pid(pid)
                    if pid.local_parts(self.state.identity_domain()).is_none())
                    && ack.is_some()
                {
                    Err(ProcessEffectError::RemoteUnsupported)
                } else {
                    let reason = match &target {
                        HostMonitorTarget::Pid(pid)
                            if pid.local_parts(self.state.identity_domain()).is_none() =>
                        {
                            if pid.node_atom() == self.state.local_node() {
                                erly_symbols::Atom::known("noproc")
                            } else {
                                erly_symbols::Atom::known("noconnection")
                            }
                        }
                        _ => erly_symbols::Atom::known("noproc"),
                    };
                    match self.commit_selected_native_host_monitor(&from, &target, &ref_, reason) {
                        Ok(()) => Ok(ProcessEffectOutcome::Done),
                        Err(()) => {
                            assert!(self.pending_selected_host_relationship.is_none());
                            self.pending_selected_host_relationship =
                                Some(PendingSelectedHostRelationship::from_operation(Some(
                                    HostOp::Monitor {
                                        from,
                                        target,
                                        ref_,
                                        deferred,
                                        ack,
                                    },
                                )));
                            return None;
                        }
                    }
                };
                if let Some(ack) = ack {
                    ack.complete(outcome);
                }
                None
            }
            HostOp::CommitMonitor { from, target, ref_ } => {
                if from.local_parts(self.state.identity_domain()).is_some()
                    && self.resident_is_alive(&from)
                    && !matches!(&target, HostMonitorTarget::Pid(pid)
                        if pid.local_parts(self.state.identity_domain()).is_none())
                    && self
                        .commit_selected_native_host_monitor(
                            &from,
                            &target,
                            &ref_,
                            erly_symbols::Atom::known("noproc"),
                        )
                        .is_err()
                {
                    assert!(self.pending_selected_host_relationship.is_none());
                    self.pending_selected_host_relationship =
                        Some(PendingSelectedHostRelationship::from_operation(Some(
                            HostOp::CommitMonitor { from, target, ref_ },
                        )));
                }
                None
            }
            HostOp::Demonitor { from, ref_, ack } => {
                let outcome = if from.local_parts(self.state.identity_domain()).is_none()
                    || !self.resident_is_alive(&from)
                {
                    Err(ProcessEffectError::ProcessGone)
                } else {
                    match self.commit_selected_native_host_demonitor(&from, &ref_) {
                        Ok(active) => Ok(ProcessEffectOutcome::Demonitored(active)),
                        Err(()) => {
                            assert!(self.pending_selected_host_relationship.is_none());
                            self.pending_selected_host_relationship =
                                Some(PendingSelectedHostRelationship::from_operation(Some(
                                    HostOp::Demonitor { from, ref_, ack },
                                )));
                            return None;
                        }
                    }
                };
                if let Some(ack) = ack {
                    ack.complete(outcome);
                }
                None
            }
            HostOp::Link {
                from,
                to,
                deferred,
                ack,
            } => {
                let outcome = if from.local_parts(self.state.identity_domain()).is_none()
                    || !self.resident_is_alive(&from)
                {
                    Err(ProcessEffectError::ProcessGone)
                } else if to.local_parts(self.state.identity_domain()).is_none() {
                    Err(ProcessEffectError::RemoteUnsupported)
                } else if deferred {
                    if self.resident_is_alive_observed(&to) {
                        let commit = from != to
                            && self
                                .with_resident(&from, |process| {
                                    !process.selected_process_link_state(&to).0
                                })
                                .unwrap_or(false);
                        Ok(ProcessEffectOutcome::LinkPrepared { commit })
                    } else {
                        Err(ProcessEffectError::NoProcess)
                    }
                } else {
                    match self.commit_selected_native_host_link(&from, &to) {
                        Ok(SelectedNativeHostLinkOutcome::Linked) => Ok(ProcessEffectOutcome::Done),
                        Ok(SelectedNativeHostLinkOutcome::Missing) => {
                            Err(ProcessEffectError::NoProcess)
                        }
                        Ok(SelectedNativeHostLinkOutcome::Contained) => {
                            Err(ProcessEffectError::ProcessGone)
                        }
                        Err(()) => {
                            assert!(self.pending_selected_host_relationship.is_none());
                            self.pending_selected_host_relationship =
                                Some(PendingSelectedHostRelationship::from_operation(Some(
                                    HostOp::Link {
                                        from,
                                        to,
                                        deferred,
                                        ack,
                                    },
                                )));
                            return None;
                        }
                    }
                };
                if let Some(ack) = ack {
                    ack.complete(outcome);
                }
                None
            }
            HostOp::CommitLink { from, to } => {
                if from.local_parts(self.state.identity_domain()).is_none()
                    || !self.resident_is_alive(&from)
                    || to.local_parts(self.state.identity_domain()).is_none()
                {
                    return None;
                }
                let attempt = match self.commit_selected_native_host_link(&from, &to) {
                    Ok(SelectedNativeHostLinkOutcome::Missing) => {
                        self.publish_selected_native_host_link_noproc(&from, &to)
                    }
                    attempt => attempt,
                };
                if attempt.is_err() {
                    assert!(self.pending_selected_host_relationship.is_none());
                    self.pending_selected_host_relationship =
                        Some(PendingSelectedHostRelationship::from_operation(Some(
                            HostOp::CommitLink { from, to },
                        )));
                }
                None
            }
            HostOp::Unlink { from, to, ack } => {
                let outcome = if from.local_parts(self.state.identity_domain()).is_none()
                    || !self.resident_is_alive(&from)
                {
                    Err(ProcessEffectError::ProcessGone)
                } else if to.local_parts(self.state.identity_domain()).is_none() {
                    Err(ProcessEffectError::RemoteUnsupported)
                } else {
                    match self.commit_selected_native_host_unlink(&from, &to) {
                        Ok(SelectedNativeHostLinkOutcome::Contained) => {
                            Err(ProcessEffectError::ProcessGone)
                        }
                        Ok(_) => Ok(ProcessEffectOutcome::Done),
                        Err(()) => {
                            assert!(self.pending_selected_host_relationship.is_none());
                            self.pending_selected_host_relationship =
                                Some(PendingSelectedHostRelationship::from_operation(Some(
                                    HostOp::Unlink { from, to, ack },
                                )));
                            return None;
                        }
                    }
                };
                if let Some(ack) = ack {
                    ack.complete(outcome);
                }
                None
            }
            op => Some(op),
        }
    }

    #[cfg(not(feature = "beam"))]
    pub(crate) fn drain_native_signals(&mut self) -> bool {
        let pids: Vec<_> = self.fibers.keys().cloned().collect();
        let mut progressed = false;
        for pid in &pids {
            progressed |= self.drain_native_process_signals(pid);
        }
        let defaults = self.state().cached_pending_work_defaults();
        let candidates: Vec<_> = if defaults.pending_messages().is_some() {
            pids.into_iter().chain(self.rust_host_pids()).collect()
        } else if !self.has_pending_work_limited_residents() {
            return progressed;
        } else {
            self.pending_work_limited_pids()
                .into_iter()
                .filter(|limited| {
                    self.host_attachments.contains(limited) || self.fibers.contains(limited)
                })
                .collect()
        };
        // A folded signal can become a mailbox message. Recheck only the
        // native homes selected by VM policy or a process-local constraint. With
        // unbounded defaults, ordinary native homes do no post-fold work.
        let overloaded: Vec<_> = candidates
            .into_iter()
            .filter_map(|pid| {
                self.with_resident(&pid, |process| {
                    let limit = defaults
                        .tightened_with(process.pending_work_limits())
                        .pending_messages()?;
                    (process.pending_message_len() as u64 >= limit.get())
                        .then_some((process.pid.clone(), limit))
                })
                .flatten()
            })
            .collect();
        for (pid, limit) in overloaded {
            self.terminate_native_selected_pending_overflow(
                &pid,
                PendingWorkOverflowReason {
                    kind: dreamvm_process::PendingWorkKind::PendingMessages,
                    limit,
                },
            );

            progressed = true;
        }
        progressed
    }

    /// Fold queued signals into one native process in unified-inbox order.
    ///
    /// Besides lifecycle bookkeeping, a BEAM-capable kernel executes system
    /// tasks here for processes that have no interpreter loop of their own.
    #[cfg(any(test, not(feature = "beam")))]
    pub(crate) fn drain_native_process_signals(&mut self, resident_pid: &DreamPid) -> bool {
        if self.resident_has_pending_owner_exit(resident_pid) {
            return false;
        }

        let allow_selected_system_task_service = !self.resident_has_pending_service(resident_pid);

        self.drain_native_process_signals_with_service(
            resident_pid,
            allow_selected_system_task_service,
            #[cfg(feature = "beam")]
            None,
            #[cfg(feature = "beam")]
            None,
            #[cfg(feature = "beam")]
            None,
        )
    }

    /// Fold native signals while an earlier Service marker retains exclusive
    /// authority to retry accepted selected system tasks.
    #[cfg(all(test, feature = "beam"))]
    pub(crate) fn drain_native_process_signals_without_service(
        &mut self,
        resident_pid: &DreamPid,
    ) -> bool {
        self.drain_native_process_signals_with_service(
            resident_pid,
            false,
            #[cfg(feature = "beam")]
            None,
            #[cfg(feature = "beam")]
            None,
            #[cfg(feature = "beam")]
            None,
        )
    }

    #[cfg(all(feature = "beam", test))]
    // The progress channel records accepted or consumed source work. The
    // Boolean return also reports attempted trace service and is not a retry
    // admission witness.
    pub(crate) fn drain_selected_signals_with_progress(
        &mut self,
        pid: &DreamPid,
        ports: &mut dreamvm_port::PortTable,
        deliveries: &Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
        progress: &mut bool,
    ) -> bool {
        if self.resident_has_pending_owner_exit(pid) {
            return false;
        }
        self.drain_native_process_signals_with_service(
            pid,
            true,
            Some(progress),
            Some(ports),
            Some(deliveries),
        )
    }

    #[cfg(feature = "beam")]
    pub(crate) fn drain_selected_signals_with_budget(
        &mut self,
        pid: &DreamPid,
        ports: &mut dreamvm_port::PortTable,
        deliveries: &Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
        progress: &mut bool,
        limit: Option<dreamvm_process::SignalInvocationLimit>,
    ) -> SelectedSignalDrainOutcome {
        if self.resident_has_pending_owner_exit(pid) {
            return SelectedSignalDrainOutcome::Terminated;
        }
        self.with_resident_mut(pid, |process| process.begin_signal_invocation(limit));
        let mut budget_yield = false;
        self.drain_native_process_signals_with_service_budget(
            pid,
            true,
            Some(progress),
            Some(ports),
            Some(deliveries),
            limit,
            &mut budget_yield,
        );
        if self.resident_has_pending_owner_exit(pid) || !self.resident_is_alive(pid) {
            SelectedSignalDrainOutcome::Terminated
        } else if budget_yield {
            SelectedSignalDrainOutcome::BudgetYield
        } else if self
            .with_resident(pid, |process| {
                process.has_pending_signals() || process.resident_signal_fold_request().is_some()
            })
            .unwrap_or(false)
        {
            SelectedSignalDrainOutcome::Retry
        } else {
            SelectedSignalDrainOutcome::Drained
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn drive_selected_deferred_message(
        &mut self,
        pid: &DreamPid,
    ) -> DeferredMessageSliceOutcome {
        match self.resident_encode_fenced(pid) {
            Some(false) => {}
            Some(true) => return DeferredMessageSliceOutcome::Absent,
            None => return DeferredMessageSliceOutcome::Retry,
        }
        if self.gc_source_is_frozen(pid) {
            return DeferredMessageSliceOutcome::Retry;
        }
        let Some(kind) = self.resident_execution_kind(pid) else {
            return DeferredMessageSliceOutcome::Absent;
        };
        let atom_table = Arc::clone(&self.atom_table);
        let outcome = match kind {
            ResidentExecutionKind::Beam | ResidentExecutionKind::Taskless => {
                let Ok((state, residents, absence)) = self.split_resident_gc_owner(pid) else {
                    return DeferredMessageSliceOutcome::Retry;
                };
                let Some(mut lease) = residents
                    .lease_pid(pid)
                    .expect("a classified deferred-message owner retains Store authority")
                else {
                    return DeferredMessageSliceOutcome::Absent;
                };
                let term_lease = state.term_domain_lease();
                let outcome = match kind {
                    ResidentExecutionKind::Beam => lease
                        .with_active_beam(|scope| {
                            let (task, mut heap_scope, store_roots, mut resident) =
                                scope.into_parts();
                            let prefix = resident.has_required_inbox_prefix();
                            if prefix
                                && (!resident.required_inbox_prefix_folds_signals()
                                    || resident.required_inbox_prefix_work_complete(
                                        heap_scope.is_encode_fenced(),
                                    ))
                            {
                                return DeferredMessageSliceOutcome::Absent;
                            }
                            let candidate = if resident.self_snapshot_prefix() {
                                resident
                                    .process()
                                    .inbox
                                    .next_inner_deferred_message_signal()
                            } else if prefix {
                                resident
                                    .process()
                                    .inbox
                                    .next_private_deferred_message_signal()
                            } else {
                                resident.process().inbox.next_deferred_message_signal()
                            };
                            if candidate.is_none()
                                && !resident.process().has_pending_owned_system_task_ids()
                            {
                                return DeferredMessageSliceOutcome::Absent;
                            }
                            let (x_extent, y_extent) =
                                task.interp.suspended_execution_root_extents();
                            let plan = RootCountPlan::running(
                                resident.process(),
                                &task.interp,
                                x_extent,
                                y_extent,
                                task.parked_apply_task(),
                            );
                            let authorities = BeamResidentRootAuthorities {
                                state: state.gc_root_authorities(),
                                store: store_roots,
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
                            RunningRootInventory::new(scope, plan).drive_deferred_message_slice(
                                &mut heap_scope,
                                term_lease,
                                &atom_table,
                                candidate,
                            )
                        })
                        .expect("the classified BEAM owner retains its exact task"),
                    ResidentExecutionKind::Taskless => lease
                        .with_taskless_gc_scope(|process, mut heap_scope, store_roots| {
                            let candidate = process.inbox.next_deferred_message_signal();
                            if candidate.is_none() && !process.has_pending_owned_system_task_ids() {
                                return DeferredMessageSliceOutcome::Absent;
                            }
                            let plan = RootCountPlan::taskless(process);
                            let authorities = TasklessResidentRootAuthorities {
                                state: state.gc_root_authorities(),
                                store: store_roots,
                            };
                            let scope = RootScope::split_taskless(
                                process,
                                authorities,
                                TasklessNativeOwnerAuthority { absence },
                            );
                            RunningRootInventory::new(scope, plan).drive_deferred_message_slice(
                                &mut heap_scope,
                                term_lease,
                                &atom_table,
                                candidate,
                            )
                        })
                        .unwrap_or(DeferredMessageSliceOutcome::Retry),
                    _ => unreachable!(),
                };
                let _ = lease.restore_origin();
                outcome
            }
            ResidentExecutionKind::RustHost => {
                let Some((directory, key)) = self.host_attachments.active_identity(pid) else {
                    return DeferredMessageSliceOutcome::Retry;
                };
                let Ok((state, residents, native_owner)) = self.split_rust_host_gc_owner(
                    pid,
                    directory,
                    crate::host_attachment::RustHostEffectPurpose::Live,
                ) else {
                    return DeferredMessageSliceOutcome::Retry;
                };
                let Some(mut lease) = residents
                    .lease_pid(pid)
                    .expect("an active RustHost retains Store authority")
                else {
                    return DeferredMessageSliceOutcome::Absent;
                };
                let term_lease = state.term_domain_lease();
                let outcome = lease
                    .with_rust_host_gc_scope(key, |process, mut heap_scope, mut store_roots| {
                        let candidate = process.inbox.next_deferred_message_signal();
                        if candidate.is_none() && !process.has_pending_owned_system_task_ids() {
                            return DeferredMessageSliceOutcome::Absent;
                        }
                        let plan = RootCountPlan::rust_host(process);
                        let authorities = RustHostResidentRootAuthorities {
                            state: state.gc_root_authorities(),
                            store: store_roots.reborrow(),
                        };
                        let scope = RootScope::split_rust_host(process, authorities, native_owner);
                        RustHostRootInventory::new(scope, plan).drive_deferred_message_slice(
                            &mut heap_scope,
                            term_lease,
                            &atom_table,
                            candidate,
                        )
                    })
                    .unwrap_or(DeferredMessageSliceOutcome::Retry);
                let _ = lease.restore_origin();
                outcome
            }
            ResidentExecutionKind::PendingSpawn | ResidentExecutionKind::Fiber => {
                DeferredMessageSliceOutcome::Retry
            }
        };
        match outcome {
            DeferredMessageSliceOutcome::Installed {
                mut retirement_incident,
                retired,
            } => {
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match retired {
                        Some(crate::root_inventory::DeferredSliceRetirement::Message(entry)) => {
                            drop(entry)
                        }
                        Some(crate::root_inventory::DeferredSliceRetirement::SystemTaskId(
                            source,
                        )) => drop(source),
                        None => {}
                    }))
                {
                    crate::host_attachment::retire_panic_contained(incident);
                    retirement_incident = true;
                }
                DeferredMessageSliceOutcome::Installed {
                    retirement_incident,
                    retired: None,
                }
            }
            other => other,
        }
    }

    #[cfg(feature = "beam")]
    fn drive_selected_signal_fold_message(
        &mut self,
        pid: &DreamPid,
        request: ResidentSignalFoldRequest,
        priority: bool,
        monitor_ref: Option<DreamRef>,
        signal_count_units: u64,
        count_priority_insert: bool,
    ) -> ResidentSignalFoldSliceOutcome {
        let Some(kind) = self.resident_execution_kind(pid) else {
            return ResidentSignalFoldSliceOutcome::Absent;
        };
        if kind == ResidentExecutionKind::Beam
            && !priority
            && let Ok(down_idx) = self.atom_table.intern("DOWN")
            && let Ok(process_idx) = self.atom_table.intern("process")
        {
            let fast_outcome = {
                let Ok((state, residents, _absence)) = self.split_resident_gc_owner(pid) else {
                    return ResidentSignalFoldSliceOutcome::Retry;
                };
                let Some(mut lease) = residents
                    .lease_pid(pid)
                    .expect("a classified signal-fold owner retains Store authority")
                else {
                    return ResidentSignalFoldSliceOutcome::Absent;
                };
                let term_lease = state.term_domain_lease();
                let monitor_ref_clone = monitor_ref.clone();
                let result = lease
                    .with_active_beam(|scope| {
                        let (_task, mut heap_scope, _store_roots, mut resident) =
                            scope.into_parts();
                        let Ok(down_atom) = heap_scope.atom(&down_idx) else {
                            return Ok(None);
                        };
                        let Ok(process_atom) = heap_scope.atom(&process_idx) else {
                            return Ok(None);
                        };
                        resident
                            .process_mut()
                            .try_fold_nonmoving_resident_down_signal(
                                request,
                                false,
                                monitor_ref_clone,
                                &mut heap_scope,
                                term_lease,
                                down_atom,
                                process_atom,
                            )
                    })
                    .expect("the classified BEAM signal-fold owner retains its task");
                let _ = lease.restore_origin();
                result
            };
            match fast_outcome {
                Ok(Some(priority_insert_count_units)) => {
                    self.with_resident_mut(pid, |process| {
                        process.add_signal_count_units(
                            signal_count_units
                                + if count_priority_insert {
                                    priority_insert_count_units
                                } else {
                                    0
                                },
                        )
                    });
                    return ResidentSignalFoldSliceOutcome::Installed {
                        retirement_incident: false,
                        priority_insert_count_units,
                    };
                }
                Ok(None) => {}
                Err(()) => return ResidentSignalFoldSliceOutcome::Retry,
            }
        }
        let Some(message_plan) = self
            .with_resident(pid, |process| {
                process.prepare_resident_signal_fold_message(request)
            })
            .and_then(Result::ok)
        else {
            return ResidentSignalFoldSliceOutcome::Retry;
        };
        let atom_table = Arc::clone(&self.atom_table);
        match kind {
            ResidentExecutionKind::Beam | ResidentExecutionKind::Taskless => {
                let Ok((state, residents, absence)) = self.split_resident_gc_owner(pid) else {
                    return ResidentSignalFoldSliceOutcome::Retry;
                };
                let Some(mut lease) = residents
                    .lease_pid(pid)
                    .expect("a classified signal-fold owner retains Store authority")
                else {
                    return ResidentSignalFoldSliceOutcome::Absent;
                };
                let term_lease = state.term_domain_lease();
                let outcome = match kind {
                    ResidentExecutionKind::Beam => lease
                        .with_active_beam(|scope| {
                            let (task, mut heap_scope, mut store_roots, mut resident) =
                                scope.into_parts();
                            let (x_extent, y_extent) =
                                task.interp.suspended_execution_root_extents();
                            let root_plan = RootCountPlan::running(
                                resident.process(),
                                &task.interp,
                                x_extent,
                                y_extent,
                                task.parked_apply_task(),
                            );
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
                            RunningRootInventory::new(scope, root_plan)
                                .drive_resident_signal_fold_slice(
                                    &mut heap_scope,
                                    term_lease,
                                    &atom_table,
                                    request,
                                    message_plan,
                                    priority,
                                    monitor_ref,
                                )
                        })
                        .expect("the classified BEAM signal-fold owner retains its task"),
                    ResidentExecutionKind::Taskless => lease
                        .with_taskless_gc_scope(|process, mut heap_scope, store_roots| {
                            let root_plan = RootCountPlan::taskless(process);
                            let authorities = TasklessResidentRootAuthorities {
                                state: state.gc_root_authorities(),
                                store: store_roots,
                            };
                            let scope = RootScope::split_taskless(
                                process,
                                authorities,
                                TasklessNativeOwnerAuthority { absence },
                            );
                            RunningRootInventory::new(scope, root_plan)
                                .drive_resident_signal_fold_slice(
                                    &mut heap_scope,
                                    term_lease,
                                    &atom_table,
                                    request,
                                    message_plan,
                                    priority,
                                    monitor_ref,
                                )
                        })
                        .unwrap_or(ResidentSignalFoldSliceOutcome::Retry),
                    _ => unreachable!(),
                };
                let _ = lease.restore_origin();
                if let ResidentSignalFoldSliceOutcome::Installed {
                    priority_insert_count_units,
                    ..
                } = &outcome
                {
                    self.with_resident_mut(pid, |process| {
                        process.add_signal_count_units(
                            signal_count_units
                                + if count_priority_insert {
                                    *priority_insert_count_units
                                } else {
                                    0
                                },
                        )
                    });
                }
                outcome
            }
            ResidentExecutionKind::RustHost => {
                let Some((directory, key)) = self.host_attachments.active_identity(pid) else {
                    return ResidentSignalFoldSliceOutcome::Retry;
                };
                let Ok((state, residents, native_owner)) = self.split_rust_host_gc_owner(
                    pid,
                    directory,
                    crate::host_attachment::RustHostEffectPurpose::Live,
                ) else {
                    return ResidentSignalFoldSliceOutcome::Retry;
                };
                let Some(mut lease) = residents
                    .lease_pid(pid)
                    .expect("an active RustHost signal-fold owner retains Store authority")
                else {
                    return ResidentSignalFoldSliceOutcome::Absent;
                };
                let term_lease = state.term_domain_lease();
                let outcome = lease
                    .with_rust_host_gc_scope(key, |process, mut heap_scope, mut store_roots| {
                        let root_plan = RootCountPlan::rust_host(process);
                        let authorities = RustHostResidentRootAuthorities {
                            state: state.gc_root_authorities(),
                            store: store_roots.reborrow(),
                        };
                        let scope = RootScope::split_rust_host(process, authorities, native_owner);
                        RustHostRootInventory::new(scope, root_plan)
                            .drive_resident_signal_fold_slice(
                                &mut heap_scope,
                                term_lease,
                                &atom_table,
                                request,
                                message_plan,
                                priority,
                                monitor_ref,
                            )
                    })
                    .unwrap_or(ResidentSignalFoldSliceOutcome::Retry);
                let _ = lease.restore_origin();
                if let ResidentSignalFoldSliceOutcome::Installed {
                    priority_insert_count_units,
                    ..
                } = &outcome
                {
                    self.with_resident_mut(pid, |process| {
                        process.add_signal_count_units(
                            signal_count_units
                                + if count_priority_insert {
                                    *priority_insert_count_units
                                } else {
                                    0
                                },
                        )
                    });
                }
                outcome
            }
            ResidentExecutionKind::PendingSpawn | ResidentExecutionKind::Fiber => {
                ResidentSignalFoldSliceOutcome::Retry
            }
        }
    }

    /// Build a converting native signal with the complete process word census.
    /// The original signal and its arrival marker remain installed on every
    /// preparation refusal. The native execution owner is retained beside the
    /// Store and ProcessState root proofs through the heap commit.
    #[cfg(not(feature = "beam"))]
    fn drive_selected_signal_fold_message(
        &mut self,
        pid: &DreamPid,
        request: ResidentSignalFoldRequest,
        priority: bool,
        monitor_ref: Option<DreamRef>,
        signal_count_units: u64,
        count_priority_insert: bool,
    ) -> ResidentSignalFoldSliceOutcome {
        let Some(message_plan) = self
            .with_resident(pid, |process| {
                process.prepare_resident_signal_fold_message(request)
            })
            .and_then(Result::ok)
        else {
            return ResidentSignalFoldSliceOutcome::Retry;
        };
        let Self {
            state,
            residents,
            host_attachments,
            fibers,
            ..
        } = self;
        residents
            .claim_current_thread()
            .expect("native signal fold stays on its Store home");
        let Some(mut lease) = residents
            .lease_pid(pid)
            .expect("a selected signal retains Store identity")
        else {
            return ResidentSignalFoldSliceOutcome::Absent;
        };
        let Some(holder) = native_selected_holder_root_authority(
            lease.execution_kind(),
            pid,
            lease.address().directory_generation(),
            host_attachments,
            fibers,
        ) else {
            lease.finish_parked();
            return ResidentSignalFoldSliceOutcome::Retry;
        };
        let term_lease = state.term_domain_lease();
        let atom_table = state.atom_table();
        let state_roots = state.gc_root_authorities();
        let result = lease.with_native_selected_action_gc_scope(
            |process, mut heap_scope, store_roots, _action| {
                if process.resident_signal_fold_request() != Some(request) {
                    return ResidentSignalFoldSliceOutcome::Absent;
                }
                let publication = match process.reserve_resident_signal_fold_message_publication(
                    request,
                    priority,
                    monitor_ref,
                ) {
                    Ok(publication) => publication,
                    Err(()) => return ResidentSignalFoldSliceOutcome::Retry,
                };
                let mut publication = Some(publication);
                let (plan, root_count) = message_plan.into_parts();
                let counts = process.execution_root_counts();
                if counts.get(dreamvm_process::ProcessExecutionRootKind::ResidentSignalFold)
                    != root_count
                {
                    let _ = process.cancel_resident_signal_fold_publication(
                        publication
                            .take()
                            .expect("one fold retains its reservation"),
                    );
                    return ResidentSignalFoldSliceOutcome::Retry;
                }
                let mut ordinals = Vec::new();
                if ordinals.try_reserve_exact(root_count).is_err() {
                    let _ = process.cancel_resident_signal_fold_publication(
                        publication
                            .take()
                            .expect("one fold retains its reservation"),
                    );
                    return ResidentSignalFoldSliceOutcome::Retry;
                }
                let mut ordinal = 0usize;
                let census = process.visit_execution_roots_mut(|kind, _slot| {
                    if kind == dreamvm_process::ProcessExecutionRootKind::ResidentSignalFold {
                        ordinals.push(ordinal);
                    }
                    ordinal += 1;
                });
                census.retain_selected();
                if ordinal != counts.total() || ordinals.len() != root_count {
                    let _ = process.cancel_resident_signal_fold_publication(
                        publication
                            .take()
                            .expect("one fold retains its reservation"),
                    );
                    return ResidentSignalFoldSliceOutcome::Retry;
                }
                let Ok(root_map) = dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                    counts.total(),
                    ordinals.into_boxed_slice(),
                ) else {
                    let _ = process.cancel_resident_signal_fold_publication(
                        publication
                            .take()
                            .expect("one fold retains its reservation"),
                    );
                    return ResidentSignalFoldSliceOutcome::Retry;
                };
                let mut retained_zero_roots = None;
                let (prepared, preparation_failed) = match heap_scope.prepare_term_build(
                    term_lease,
                    plan,
                    root_map,
                    |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                    |admission| {
                        let (mut roots, zero, refresh) = admit_native_selected_process_roots(
                            process,
                            state_roots,
                            store_roots,
                            holder,
                            admission,
                            NativeSelectedRootOrder::ProcessVisit,
                        )
                        .map_err(|_| ())?;
                        roots.retain_post_rewrite(refresh);
                        retained_zero_roots = Some(zero);
                        Ok::<_, ()>(roots)
                    },
                ) {
                    Ok(prepared) => (Some(prepared), false),
                    Err(_) => (None, true),
                };
                if preparation_failed {
                    // End the complete root loan before cancelling the reservation.
                    drop(prepared);
                    #[allow(clippy::drop_non_drop)]
                    drop(retained_zero_roots);
                    let _ = process.cancel_resident_signal_fold_publication(
                        publication
                            .take()
                            .expect("one fold retains its reservation"),
                    );
                    return ResidentSignalFoldSliceOutcome::Retry;
                }
                let prepared =
                    prepared.expect("successful native fold preparation retains its builder");
                let Some(retained_zero_roots) = retained_zero_roots else {
                    unreachable!("a prepared native fold admits its complete inventory")
                };
                let commit = prepared.build();
                let Ok(commit) = commit else {
                    // End the inventory loan before cancelling its resident reservation.
                    #[allow(clippy::drop_non_drop)]
                    drop(retained_zero_roots);
                    let _ = process.cancel_resident_signal_fold_publication(
                        publication
                            .take()
                            .expect("one fold retains its reservation"),
                    );
                    return ResidentSignalFoldSliceOutcome::Retry;
                };
                let (built, _objects, _words, retirement_incident) = commit.into_parts();
                let mut output = [heap_scope.nil()];
                let _literal_area_admissions = heap_scope
                    .unpack_built_tuple_into_slice(built, &mut output)
                    .unwrap_or_else(|_| panic!("one signal fold selects its single-message tuple"));
                retained_zero_roots.retain();
                // End the inventory loan before publishing into the resident.
                #[allow(clippy::drop_non_drop)]
                drop(retained_zero_roots);
                let priority_insert_count_units = process.publish_resident_signal_fold(
                    request,
                    publication
                        .take()
                        .expect("one committed fold retains its reservation"),
                    output[0],
                );
                ResidentSignalFoldSliceOutcome::Installed {
                    retirement_incident,
                    priority_insert_count_units,
                }
            },
        );
        lease.finish_parked();
        let outcome = result.unwrap_or(ResidentSignalFoldSliceOutcome::Retry);
        if let ResidentSignalFoldSliceOutcome::Installed {
            priority_insert_count_units,
            ..
        } = &outcome
        {
            self.with_resident_mut(pid, |process| {
                process.add_signal_count_units(
                    signal_count_units
                        + if count_priority_insert {
                            *priority_insert_count_units
                        } else {
                            0
                        },
                )
            });
        }
        outcome
    }

    fn prepare_selected_reply_demonitor(
        &mut self,
        owner: &DreamPid,
        alias: &DreamRef,
    ) -> Result<Option<PreparedSelectedReplyDemonitor>, ()> {
        let Some((reference, target)) = self
            .with_resident(owner, |process| {
                let rare = process.rare_opt()?;
                // Keep first-entry hits cheap before constructing a key. Unique
                // registry identities make an exact non-reply match final too.
                let (reference, _) = {
                    let first = rare.alias_monitors_out.iter().next()?;
                    let (reference, mode) = if first.0 == alias {
                        first
                    } else if rare.alias_monitors_out.len() == 1 {
                        return None;
                    } else {
                        rare.alias_monitors_out.get_key_value(alias)?
                    };
                    matches!(mode, dreamvm_process::AliasMonitorMode::ReplyDemonitor)
                        .then_some((reference, mode))?
                };
                let target = rare.monitors_out.get(reference)?.process_pid()?.clone();
                Some((reference.clone(), target))
            })
            .flatten()
        else {
            return Ok(None);
        };
        if target.local_parts(self.state().identity_domain()).is_none() {
            #[cfg(not(feature = "beam"))]
            return Ok(None);
            #[cfg(feature = "beam")]
            {
                let pending = dreamvm_process::PendingDistDemonitor {
                    watcher: owner.clone(),
                    target: dreamvm_process::DistMonitorTarget::Pid(target.clone()),
                    ref_: reference.clone(),
                };
                let admission = self
                    .state_mut()
                    .prepare_selected_dist_demonitor(pending)
                    .map_err(|_| ())?;
                return Ok(Some(PreparedSelectedReplyDemonitor::Remote {
                    reference,
                    target,
                    admission,
                }));
            }
        }
        if self.with_resident(&target, |_| true).unwrap_or(false) {
            return Ok(Some(PreparedSelectedReplyDemonitor::Local {
                reference,
                target,
            }));
        }
        let Some(route) = self.state().prepare_resident_delivery_route(&target)? else {
            // The target can exit after sending an alias reply but before this
            // owner folds it. No target-side monitor remains to demonitor.
            return Ok(Some(PreparedSelectedReplyDemonitor::Local {
                reference,
                target,
            }));
        };
        let delivery = route
            .prepare_process_demonitor(reference.clone())
            .map_err(|_| ())?;
        Ok(Some(PreparedSelectedReplyDemonitor::Sibling {
            reference,
            target,
            delivery,
        }))
    }

    fn commit_selected_reply_demonitor(
        &mut self,
        owner: &DreamPid,
        alias: &DreamRef,
        prepared: PreparedSelectedReplyDemonitor,
    ) -> Result<(), crate::host_attachment::HostPanic> {
        let (reference, target) = match prepared {
            PreparedSelectedReplyDemonitor::Local { reference, target } => {
                self.with_resident_mut(&target, |process| {
                    process.remove_incoming_monitor(&reference);
                });
                (reference, target)
            }
            PreparedSelectedReplyDemonitor::Sibling {
                reference,
                target,
                delivery,
            } => {
                self.with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
                })?;
                (reference, target)
            }
            #[cfg(feature = "beam")]
            PreparedSelectedReplyDemonitor::Remote {
                reference,
                target,
                admission,
            } => {
                self.state_mut().commit_selected_dist_demonitor(admission);
                (reference, target)
            }
        };
        let removed = self
            .with_resident_mut(owner, |process| {
                let rare = process.rare_mut();
                let target_matches = rare
                    .monitors_out
                    .get(&reference)
                    .and_then(dreamvm_process::OutgoingMonitorTarget::process_pid)
                    == Some(&target);
                if target_matches {
                    rare.monitors_out.remove(&reference);
                    rare.priority_monitors_out.remove(&reference);
                    rare.alias_monitors_out.remove(&reference);
                }
                target_matches
            })
            .unwrap_or(false);
        assert!(removed, "a prepared reply-demonitor retains its origin");
        let selected_tag = self
            .with_resident_mut(owner, |process| {
                process
                    .rare_opt_mut()
                    .and_then(|rare| rare.selected_monitor_tags.remove(&reference))
            })
            .flatten();
        self.state_mut().remove_alias(alias);
        if let Some(incident) = retire_selected_send_values(selected_tag) {
            crate::host_attachment::retire_panic_contained(incident);
        }
        Ok(())
    }

    /// Release the original fold only after its accepted timer frontier settles.
    fn finish_selected_suspension_fold(
        &mut self,
        pid: &DreamPid,
        request: dreamvm_process::ResidentSignalFoldRequest,
        outcome: Option<(dreamvm_resources::ProcessSuspensionResult, bool)>,
    ) -> SelectedSignalFoldService {
        use dreamvm_resources::ProcessSuspensionResult as Result;
        let signal = self
            .with_resident_mut(pid, |process| {
                process.take_discarded_resident_signal_fold(request)
            })
            .expect("original suspension resident")
            .expect("original suspension fold");
        let dreamvm_process::ResidentSignalFoldSource::Resident(Signal::ProcessSuspensionRequest {
            mut reply,
            mut tag_reply,
            ..
        }) = signal
        else {
            unreachable!("original suspension source")
        };
        if let Some((result, suspended)) = outcome {
            reply.select_process_suspension_result(result);
            if let Some(tag) = tag_reply.as_mut() {
                tag.select_suspension_tag_status(erly_symbols::Atom::known(if suspended {
                    "suspended"
                } else {
                    "not_suspended"
                }));
            }
            // Count refusal generates no asynchronous status reply.
            if result == Result::SystemLimit
                && let Some(tag) = tag_reply.take()
                && let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(tag)))
            {
                crate::host_attachment::retire_panic_contained(incident);
            }
        }
        let mut incident = None;
        if let Some(tag) = tag_reply
            && let Err(error) = self.with_resident_owner(|owner| {
                dreamvm_process::commit_prepared_resident_signal_delivery(owner, tag)
            })
        {
            incident = Some(error);
        }
        if let Err(error) = self.with_resident_owner(|owner| {
            dreamvm_process::commit_prepared_resident_signal_delivery(owner, reply)
        }) && let Some(previous) = incident.replace(error)
        {
            crate::host_attachment::retire_panic_contained(previous);
        }
        if let Some(incident) = incident {
            self.exit_process_with_contained_incident(pid, ExitReason::SystemLimit, incident);
            return SelectedSignalFoldService::Exited;
        }
        SelectedSignalFoldService::Progressed
    }

    /// Complete admitted exit release before accepting another timer arm or body.
    pub(crate) fn settle_suspension_timer_release(&mut self, pid: &DreamPid) -> bool {
        let restore = self
            .with_resident(pid, |process| {
                process.suspend_count() == 0
                    && process.has_suspension_timer_custody()
                    && !process.has_pending_suspension_timer_pause()
                    && !process.inbox.has_pending_direct_kill()
                    && !process.has_staged_arrival_high_priority_signal()
            })
            .unwrap_or(false);
        if !restore {
            return true;
        }
        if self.rearm_recipient_timers(pid).is_err() {
            return false;
        }
        self.with_rescheduled_resident_mut(pid, |process| {
            if !process.has_suspend_hold() && process.status == ProcessStatus::Suspended {
                process.status = if process.pending_trap.is_some() {
                    ProcessStatus::TrapWaiting
                } else {
                    ProcessStatus::Runnable
                };
            }
        });
        true
    }

    fn rearm_recipient_timers(&mut self, pid: &DreamPid) -> Result<(), ()> {
        self.with_resident_owner(|owner| dreamvm_process::rearm_recipient_timers(owner, pid))
    }

    fn drive_selected_suspension_fold(
        &mut self,
        pid: &DreamPid,
        request: dreamvm_process::ResidentSignalFoldRequest,
        requester: DreamPid,
        control: dreamvm_process::signal_queue::ProcessSuspensionControl,
    ) -> SelectedSignalFoldService {
        use dreamvm_process::signal_queue::ProcessSuspensionControl as Control;
        use dreamvm_resources::ProcessSuspensionResult as Result;
        if let Some(mut pauses) = self
            .with_resident_mut(pid, |process| process.take_resident_timer_pauses(request))
            .flatten()
        {
            let mut index = 0;
            while index < pauses.len() {
                match pauses[index].commit() {
                    Ok(Some(home)) => self.state.wake_timer_cancellation_home(home),
                    Ok(None) => {}
                    Err(()) => {
                        index += 1;
                        continue;
                    }
                }
                match pauses[index].try_take() {
                    dreamvm_resources::SelectedTimerPausePoll::Ready(timer) => {
                        self.with_resident_mut(pid, |process| {
                            process.commit_recipient_timer_pause(pauses[index].reference(), timer)
                        });
                        pauses.swap_remove(index);
                    }
                    dreamvm_resources::SelectedTimerPausePoll::Pending => index += 1,
                    dreamvm_resources::SelectedTimerPausePoll::Closed => {
                        unreachable!("receipt qualifies original wheel retirement")
                    }
                }
            }
            if !pauses.is_empty() {
                self.with_resident_mut(pid, |process| {
                    process.install_resident_timer_pauses(request, pauses)
                });
                return SelectedSignalFoldService::Retry;
            }
            let suspended = self
                .with_resident(pid, |process| process.is_suspended())
                .unwrap_or(false);
            if !suspended && self.rearm_recipient_timers(pid).is_err() {
                self.with_resident_mut(pid, |process| {
                    process.install_resident_timer_pauses(request, pauses)
                });
                return SelectedSignalFoldService::Retry;
            }
            if !suspended {
                self.with_rescheduled_resident_mut(pid, |process| {
                    if !process.has_suspend_hold() && process.status == ProcessStatus::Suspended {
                        process.status = if process.pending_trap.is_some() {
                            ProcessStatus::TrapWaiting
                        } else {
                            ProcessStatus::Runnable
                        };
                    }
                });
            }
            return self.finish_selected_suspension_fold(
                pid,
                request,
                Some((Result::True, suspended)),
            );
        }
        let alive = self.state.live_set_handle().contains(&requester)
            && self
                .with_resident(pid, |process| {
                    !matches!(
                        process.status,
                        ProcessStatus::Exiting(_) | ProcessStatus::Exited
                    )
                })
                .unwrap_or(false);
        if !alive {
            return self.finish_selected_suspension_fold(pid, request, None);
        }
        match control {
            Control::Suspend {
                increment: false, ..
            } => {
                let suspended = self
                    .with_resident(pid, |process| process.is_suspended())
                    .unwrap_or(false);
                self.finish_selected_suspension_fold(pid, request, Some((Result::False, suspended)))
            }
            Control::Suspend {
                increment: true, ..
            } => {
                let first = self
                    .with_resident(pid, |process| process.suspend_count() == 0)
                    .unwrap_or(false);
                let prepared = self.with_resident_mut(pid, |process| {
                    let hold = process
                        .prepare_selected_suspend_hold(requester)
                        .map_err(|_| ())?;
                    let timers = if first {
                        process.prepare_recipient_active_timer_snapshot()?
                    } else {
                        Vec::new()
                    };
                    Ok::<_, ()>((hold, timers))
                });
                let Some(Ok((hold, mut timers))) = prepared else {
                    return self.finish_selected_suspension_fold(
                        pid,
                        request,
                        Some((Result::SystemLimit, false)),
                    );
                };
                if first
                    && let Some((reference, moved_wheel)) = self
                        .with_resident(pid, dreamvm_process::Process::receive_timer_pause_snapshot)
                        .flatten()
                {
                    if timers.try_reserve(1).is_err() {
                        return self.finish_selected_suspension_fold(
                            pid,
                            request,
                            Some((Result::SystemLimit, false)),
                        );
                    }
                    let wheel = if dreamvm_timer::arming_home_of_ref(&reference).unwrap_or(0)
                        == self.state.cross_sched_home().unwrap_or(0)
                    {
                        self.state.timers_mut().retirement_receipt()
                    } else {
                        moved_wheel.expect(
                            "moving an armed receive preserves its original cancellation custody",
                        )
                    };
                    timers.push((reference, wheel));
                }
                let mut local = Vec::new();
                let mut remote = Vec::new();
                if local.try_reserve_exact(timers.len()).is_err()
                    || remote.try_reserve_exact(timers.len()).is_err()
                {
                    return self.finish_selected_suspension_fold(
                        pid,
                        request,
                        Some((Result::SystemLimit, false)),
                    );
                }
                for (reference, wheel) in timers {
                    if dreamvm_timer::arming_home_of_ref(&reference).unwrap_or(0)
                        == self.state.cross_sched_home().unwrap_or(0)
                    {
                        local.push(reference);
                    } else {
                        let pause = match self
                            .state
                            .prepare_recipient_timer_pause(pid, reference, wheel)
                        {
                            Ok(pause) => pause,
                            Err(()) => {
                                return self.finish_selected_suspension_fold(
                                    pid,
                                    request,
                                    Some((Result::SystemLimit, false)),
                                );
                            }
                        };
                        remote.push(pause);
                    }
                }
                let first_hold = self
                    .with_rescheduled_resident_mut(pid, |process| {
                        let total = process.commit_selected_suspend_hold(hold);
                        if total == 1
                            && matches!(
                                process.status,
                                ProcessStatus::Created
                                    | ProcessStatus::Runnable
                                    | ProcessStatus::Running
                                    | ProcessStatus::Waiting
                                    | ProcessStatus::TrapWaiting
                            )
                        {
                            process.status = ProcessStatus::Suspended;
                        }
                        total == 1
                    })
                    .expect("prepared original suspension recipient");
                #[cfg(feature = "beam")]
                if first_hold {
                    // General Service owns the actual stop. Its preceding
                    // execution slice has already published its reductions;
                    // Resume must begin a fresh allowance rather than revive it.
                    let _ = self.with_beam_task_mut(pid, |task| task.reduction_accounting.close());
                }
                #[cfg(not(feature = "beam"))]
                let _ = first_hold;
                let now = dreamvm_timer::now_ms();
                for reference in local {
                    let timer = self
                        .state
                        .timers_mut()
                        .take_selected_for_pause(&reference, pid, now);
                    self.with_resident_mut(pid, |process| {
                        process.commit_recipient_timer_pause(&reference, timer)
                    });
                }
                self.with_resident_mut(pid, |process| {
                    process.install_resident_timer_pauses(request, remote)
                });
                SelectedSignalFoldService::Retry
            }
            Control::Resume => {
                let final_release = self
                    .with_resident(pid, |process| {
                        process.suspend_count() == 1
                            && process
                                .rare_opt()
                                .is_some_and(|rare| rare.suspenders.get(&requester) == Some(&1))
                    })
                    .unwrap_or(false);
                if final_release && self.rearm_recipient_timers(pid).is_err() {
                    return SelectedSignalFoldService::Retry;
                }
                let outcome = self.with_rescheduled_resident_mut(pid, |process| {
                    let result = match process.remove_suspender(&requester) {
                        Some(total) => {
                            if total == 0
                                && !process.has_suspend_hold()
                                && process.status == ProcessStatus::Suspended
                            {
                                process.status = if process.pending_trap.is_some() {
                                    ProcessStatus::TrapWaiting
                                } else {
                                    ProcessStatus::Runnable
                                };
                            }
                            Result::True
                        }
                        None => Result::Badarg,
                    };
                    (result, process.status == ProcessStatus::Suspended)
                });
                self.finish_selected_suspension_fold(pid, request, outcome)
            }
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn has_required_inbox_prefix(&self, pid: &DreamPid) -> bool {
        self.residents
            .resident_required_inbox_prefix(pid)
            .ok()
            .flatten()
            .is_some_and(|state| state.is_pending())
    }

    #[cfg(feature = "beam")]
    pub(crate) fn required_inbox_prefix_ready(&self, pid: &DreamPid) -> bool {
        self.residents
            .resident_required_inbox_prefix(pid)
            .ok()
            .flatten()
            .is_some_and(|state| state.is_ready())
    }

    #[cfg(feature = "beam")]
    pub(crate) fn is_control_signal_fetch(&self, pid: &DreamPid) -> bool {
        matches!(
            self.residents
                .resident_required_inbox_prefix(pid)
                .ok()
                .flatten(),
            Some(crate::resident_store::RequiredInboxPrefix::Draining {
                reason: crate::resident_store::RequiredInboxPrefixReason::ControlSignals,
                ..
            })
        )
    }

    /// A counted staged or installed direct kill cannot be ignored or withdrawn.
    /// Its original ordered terminal Service replaces the prefix obligation.
    /// Keep the task parked through intake refusal; no signal source retires.
    #[cfg(feature = "beam")]
    pub(crate) fn cancel_required_inbox_prefix_for_kill(&mut self, pid: &DreamPid) -> bool {
        if !self.resident_has_staged_high_priority_signal(pid)
            && !self
                .with_resident(pid, |process| process.inbox.has_pending_direct_kill())
                .unwrap_or(false)
        {
            return false;
        }
        let Ok(Some(mut lease)) = self.residents.lease_pid(pid) else {
            return false;
        };
        lease
            .with_active_beam_state(|scope| {
                let (task, _encode_fenced, mut resident) = scope.into_parts();
                task.interp.abort_resident_receive_candidate();
                resident.cancel_required_inbox_prefix_for_terminal();
            })
            .expect("required self-signal work belongs to the original BEAM task");
        if matches!(
            lease.process().status,
            ProcessStatus::Runnable | ProcessStatus::Running
        ) {
            lease.process_mut().status = ProcessStatus::Waiting;
        }
        lease.retain_immediate_general_service();
        lease.finish_parked();
        true
    }

    /// Complete the original obligation only after its fixed intake and all
    /// installed signal sources settle. The retained task keeps the same seat.
    #[cfg(feature = "beam")]
    pub(crate) fn complete_required_inbox_prefix(&mut self, pid: &DreamPid) -> bool {
        if self.resident_has_pending_relationship_trace(pid) {
            return false;
        }
        let Ok(Some(mut lease)) = self.residents.lease_pid(pid) else {
            return false;
        };
        let completed = lease
            .with_active_beam(|scope| {
                let (task, heap, _roots, mut resident) = scope.into_parts();
                if resident.required_inbox_prefix_ready() {
                    return true;
                }
                if !resident.required_inbox_prefix_work_complete(heap.is_encode_fenced())
                    || resident.process().has_selected_receive_trace_holder()
                {
                    return false;
                }
                task.interp
                    .refresh_receive_candidate_after_self_signal_drain(
                        &mut resident.process_mut().inbox,
                    )
                    .expect("required signal folds preserve the original selected receive seat");
                resident.complete_required_inbox_prefix();
                true
            })
            .unwrap_or(false);
        lease
            .restore_origin()
            .expect("self-signal completion restores its original resident");
        completed
    }

    fn prepare_native_signal_fold(
        &mut self,
        pid: &DreamPid,
    ) -> crate::resident_store::SelectedSignalFoldPreparation {
        use crate::resident_store::SelectedSignalFoldPreparation as Prepared;
        let Some(encode_fenced) = self.resident_encode_fenced(pid) else {
            return Prepared::Retry;
        };
        // A front direct kill needs no term fold. Earlier installed markers
        // remain ahead of it in the original arrival queue.
        if self
            .with_resident(pid, |process| {
                process.inbox.front_has_high_priority_signal(encode_fenced)
            })
            .unwrap_or(false)
        {
            return Prepared::Absent;
        }
        #[cfg(feature = "beam")]
        if self
            .with_resident(
                pid,
                dreamvm_process::Process::has_selected_receive_trace_holder,
            )
            .unwrap_or(false)
        {
            return Prepared::Retry;
        }
        let admission = self
            .with_resident_mut(pid, |process| {
                process.admit_next_resident_signal_fold(encode_fenced)
            })
            .unwrap_or(ResidentSignalFoldAdmission::NotFront);
        let request = match admission {
            ResidentSignalFoldAdmission::NotFront => return Prepared::Absent,
            ResidentSignalFoldAdmission::Retry => return Prepared::Retry,
            ResidentSignalFoldAdmission::Accepted(request) => request,
        };
        let suspension = self
            .with_resident(pid, |process| {
                process
                    .with_resident_signal_fold(request, |signal| match signal {
                        Signal::ProcessSuspensionRequest {
                            requester, control, ..
                        } => Some((requester.clone(), *control)),
                        _ => None,
                    })
                    .ok()
                    .flatten()
            })
            .flatten();
        if let Some((requester, control)) = suspension {
            return Prepared::Suspension {
                request,
                requester,
                control,
            };
        }
        let Some(snapshot) = self
            .with_resident(pid, |process| {
                process.resident_signal_fold_snapshot(request)
            })
            .and_then(Result::ok)
        else {
            return Prepared::Retry;
        };

        Prepared::Accepted { request, snapshot }
    }

    fn drive_next_selected_signal_fold(
        &mut self,
        pid: &DreamPid,
        resident_pid: &DreamPid,
        beam_owner: bool,
    ) -> SelectedSignalFoldService {
        use crate::resident_store::SelectedSignalFoldPreparation as Prepared;
        #[cfg(feature = "beam")]
        let prepared = if beam_owner {
            self.residents
                .prepare_beam_signal_fold(pid)
                .ok()
                .flatten()
                .unwrap_or(Prepared::Retry)
        } else {
            self.prepare_native_signal_fold(pid)
        };
        #[cfg(not(feature = "beam"))]
        let prepared = {
            let _ = beam_owner;
            self.prepare_native_signal_fold(pid)
        };
        let (request, snapshot) = match prepared {
            Prepared::Absent => return SelectedSignalFoldService::Absent,
            Prepared::Retry => return SelectedSignalFoldService::Retry,
            Prepared::Suspension {
                request,
                requester,
                control,
            } => {
                return self.drive_selected_suspension_fold(pid, request, requester, control);
            }
            Prepared::Accepted { request, snapshot } => (request, snapshot),
        };

        match snapshot {
            ResidentSignalFoldSnapshot::TimeOffsetChange { ref_id, .. } => {
                let Some((subscribed, priority)) = self.with_resident(pid, |process| {
                    (
                        process.has_time_offset_monitor(&ref_id),
                        process
                            .rare_opt()
                            .is_some_and(|rare| rare.priority_monitors_out.contains(&ref_id)),
                    )
                }) else {
                    return SelectedSignalFoldService::Retry;
                };
                if !subscribed {
                    let _ = self.with_resident_mut(pid, |process| {
                        if process
                            .take_discarded_resident_signal_fold_with_additional_units(request, 2)
                            .is_ok()
                        {
                            // PERSISTENT_MON_MSG charges its entry and stale
                            // lookup, while the discard records the common
                            // outer signal unit.
                        }
                    });
                    return SelectedSignalFoldService::Progressed;
                }
                match self
                    .drive_selected_signal_fold_message(pid, request, priority, None, 2, false)
                {
                    ResidentSignalFoldSliceOutcome::Absent
                    | ResidentSignalFoldSliceOutcome::Retry => SelectedSignalFoldService::Retry,
                    ResidentSignalFoldSliceOutcome::Installed {
                        retirement_incident,
                        ..
                    } => {
                        if retirement_incident {
                            self.exit_process(resident_pid, ExitReason::SystemLimit);
                            SelectedSignalFoldService::Exited
                        } else {
                            SelectedSignalFoldService::Progressed
                        }
                    }
                }
            }
            ResidentSignalFoldSnapshot::Down { ref_id, .. } => {
                let Some((still_subscribed, priority, deactivate_alias)) =
                    self.with_resident(pid, |process| {
                        let Some(rare) = process.rare_opt() else {
                            return (false, false, false);
                        };
                        (
                            rare.monitors_out.contains_key(&ref_id),
                            rare.priority_monitors_out.contains(&ref_id),
                            rare.alias_monitors_out.contains_key(&ref_id),
                        )
                    })
                else {
                    return SelectedSignalFoldService::Retry;
                };
                if !still_subscribed {
                    let _ = self.with_resident_mut(pid, |process| {
                        process.take_discarded_resident_signal_fold(request)
                    });
                    return SelectedSignalFoldService::Progressed;
                }
                match self.drive_selected_signal_fold_message(
                    pid,
                    request,
                    priority,
                    Some(ref_id.clone()),
                    // convert_to_down_message charges four units to build
                    // the DOWN tuple. Priority insertion adds its own base
                    // and receive-marker work in the committed Inbox path.
                    if priority { 5 } else { 9 },
                    true,
                ) {
                    ResidentSignalFoldSliceOutcome::Absent
                    | ResidentSignalFoldSliceOutcome::Retry => SelectedSignalFoldService::Retry,
                    ResidentSignalFoldSliceOutcome::Installed {
                        retirement_incident,
                        ..
                    } => {
                        let removed_alias = self
                            .with_resident_mut(pid, |process| {
                                let rare = process.rare_mut();
                                rare.monitors_out.remove(&ref_id);
                                rare.priority_monitors_out.remove(&ref_id);
                                rare.alias_monitors_out.remove(&ref_id).is_some()
                            })
                            .unwrap_or(false);
                        if deactivate_alias || removed_alias {
                            self.state_mut().remove_alias(&ref_id);
                        }
                        if retirement_incident {
                            self.exit_process(resident_pid, ExitReason::SystemLimit);
                            SelectedSignalFoldService::Exited
                        } else {
                            SelectedSignalFoldService::Progressed
                        }
                    }
                }
            }
            ResidentSignalFoldSnapshot::Exit {
                from,
                origin,
                reason,
                link_exit,
                normal_kills,
                alias_priority,
                ..
            } => {
                let source_is_valid = match &origin {
                    dreamvm_process::ResidentSignalExitOrigin::LocalSource
                    | dreamvm_process::ResidentSignalExitOrigin::LocalAlias(_) => {
                        from.local_parts(self.state().identity_domain()).is_some()
                    }
                    dreamvm_process::ResidentSignalExitOrigin::ValidatedInboundDistribution
                    | dreamvm_process::ResidentSignalExitOrigin::ValidatedInboundAlias(_) => true,
                    dreamvm_process::ResidentSignalExitOrigin::SelectedLinkFailure => {
                        link_exit
                            && self
                                .with_resident(pid, |process| {
                                    process.selected_process_link_state(&from) == (true, false)
                                })
                                .unwrap_or(false)
                    }
                };
                if !source_is_valid {
                    let _ = self.with_resident_mut(pid, |process| {
                        process
                            .take_discarded_resident_signal_fold_with_additional_units(request, 2)
                    });
                    return SelectedSignalFoldService::Progressed;
                }
                let alias_priority = match &origin {
                    dreamvm_process::ResidentSignalExitOrigin::LocalAlias(alias)
                    | dreamvm_process::ResidentSignalExitOrigin::ValidatedInboundAlias(alias) => {
                        let target = self
                            .state()
                            .resolve_selected_inbound_alias_exit(alias, alias_priority);
                        let Some((owner, priority)) = target
                            .map(|target| target.into_parts())
                            .filter(|(owner, _)| owner == pid)
                        else {
                            let _ = self.with_resident_mut(pid, |process| {
                                process.take_discarded_resident_signal_fold_with_additional_units(
                                    request, 2,
                                )
                            });
                            return SelectedSignalFoldService::Progressed;
                        };
                        let _ = owner;
                        priority
                    }
                    _ => alias_priority,
                };
                let Some((trap_exit, active_link, link_priority)) =
                    self.with_resident(pid, |process| {
                        let active_link = if link_exit {
                            process.rare_opt().is_some_and(|rare| {
                                rare.links.contains(&from)
                                    && !rare.links_unlinking.contains_key(&from)
                            })
                        } else {
                            true
                        };
                        let link_priority = link_exit
                            && process
                                .rare_opt()
                                .is_some_and(|rare| rare.priority_links.contains(&from));
                        (process.flags.trap_exit, active_link, link_priority)
                    })
                else {
                    return SelectedSignalFoldService::Retry;
                };
                if !active_link {
                    let _ = self.with_resident_mut(pid, |process| {
                        process
                            .take_discarded_resident_signal_fold_with_additional_units(request, 2)
                    });
                    self.with_resident_mut(pid, |process| {
                        let rare = process.rare_mut();
                        rare.links.remove(&from);
                        rare.priority_links.remove(&from);
                        rare.links_unlinking.remove(&from);
                    });
                    return SelectedSignalFoldService::Progressed;
                }
                let direct_kill = reason == ResidentSignalFoldReason::Kill && !link_exit;
                let convert = trap_exit && !direct_kill;
                if convert {
                    match self.drive_selected_signal_fold_message(
                        pid,
                        request,
                        link_priority || alias_priority,
                        None,
                        2,
                        true,
                    ) {
                        ResidentSignalFoldSliceOutcome::Absent
                        | ResidentSignalFoldSliceOutcome::Retry => SelectedSignalFoldService::Retry,
                        ResidentSignalFoldSliceOutcome::Installed {
                            retirement_incident,
                            ..
                        } => {
                            if link_exit {
                                self.with_resident_mut(pid, |process| {
                                    let rare = process.rare_mut();
                                    rare.links.remove(&from);
                                    rare.priority_links.remove(&from);
                                });
                            }
                            if retirement_incident {
                                self.exit_process(resident_pid, ExitReason::SystemLimit);
                                SelectedSignalFoldService::Exited
                            } else {
                                SelectedSignalFoldService::Progressed
                            }
                        }
                    }
                } else if reason == ResidentSignalFoldReason::Normal && !normal_kills {
                    let discarded = self.with_resident_mut(pid, |process| {
                        process
                            .take_discarded_resident_signal_fold_with_additional_units(request, 2)
                    });
                    if !matches!(
                        discarded,
                        Some(Ok(dreamvm_process::ResidentSignalFoldSource::Resident(
                            Signal::Exit { .. }
                        ) | dreamvm_process::ResidentSignalFoldSource::Staged(_)))
                    ) {
                        return SelectedSignalFoldService::Retry;
                    }
                    if link_exit {
                        self.with_resident_mut(pid, |process| {
                            let rare = process.rare_mut();
                            rare.links.remove(&from);
                            rare.priority_links.remove(&from);
                            rare.links_unlinking.remove(&from);
                        });
                    }
                    SelectedSignalFoldService::Progressed
                } else {
                    let source = self
                        .with_resident_mut(pid, |process| {
                            process.take_discarded_resident_signal_fold_with_additional_units(
                                request, 2,
                            )
                        })
                        .and_then(Result::ok);
                    if link_exit {
                        self.with_resident_mut(pid, |process| {
                            let rare = process.rare_mut();
                            rare.links.remove(&from);
                            rare.priority_links.remove(&from);
                        });
                    }
                    let reason = match source {
                        Some(dreamvm_process::ResidentSignalFoldSource::Resident(
                            Signal::Exit { reason, .. },
                        )) => reason,
                        Some(dreamvm_process::ResidentSignalFoldSource::Staged(recipe)) => {
                            if reason == ResidentSignalFoldReason::Abnormal {
                                let Ok(reason) = recipe.into_abnormal_exit_reason() else {
                                    unreachable!("the selected owned exit retains its exact reason")
                                };
                                self.exit_process_owned(resident_pid, Some(reason));
                                return SelectedSignalFoldService::Exited;
                            }
                            drop(recipe);
                            match reason {
                                ResidentSignalFoldReason::Normal => ExitReason::Normal,
                                ResidentSignalFoldReason::SystemLimit => ExitReason::SystemLimit,
                                ResidentSignalFoldReason::Kill => ExitReason::Kill,
                                ResidentSignalFoldReason::Killed => ExitReason::Killed,
                                ResidentSignalFoldReason::Abnormal => unreachable!(),
                            }
                        }
                        _ => return SelectedSignalFoldService::Retry,
                    };
                    let reason = if link_exit && matches!(reason, ExitReason::Kill) {
                        ExitReason::LinkedKill
                    } else {
                        reason
                    };
                    self.retain_selected_signal_exit_for_scheduler(resident_pid, reason);
                    SelectedSignalFoldService::Exited
                }
            }
            ResidentSignalFoldSnapshot::PortExit { from, reason } => {
                let trapping = self
                    .with_resident(pid, |process| process.flags.trap_exit)
                    .unwrap_or(false);
                let priority = self
                    .with_resident(pid, |process| process.selected_port_link_priority(&from))
                    .unwrap_or(false);
                if trapping {
                    match self
                        .drive_selected_signal_fold_message(pid, request, priority, None, 2, true)
                    {
                        ResidentSignalFoldSliceOutcome::Absent
                        | ResidentSignalFoldSliceOutcome::Retry => SelectedSignalFoldService::Retry,
                        ResidentSignalFoldSliceOutcome::Installed {
                            retirement_incident,
                            ..
                        } => {
                            if retirement_incident {
                                self.exit_process(resident_pid, ExitReason::SystemLimit);
                                SelectedSignalFoldService::Exited
                            } else {
                                self.with_resident_mut(pid, |process| {
                                    process.commit_selected_port_link_priority(from.clone(), false)
                                });
                                #[cfg(feature = "beam")]
                                self.record_consumed_port_link_exit(pid, &from);
                                SelectedSignalFoldService::Progressed
                            }
                        }
                    }
                } else if reason == ResidentSignalFoldReason::Normal {
                    let consumed = self.with_resident_mut(pid, |process| {
                        process
                            .take_discarded_resident_signal_fold_with_additional_units(request, 2)
                    });
                    if matches!(consumed, Some(Ok(_))) {
                        self.with_resident_mut(pid, |process| {
                            process.commit_selected_port_link_priority(from.clone(), false)
                        });
                        #[cfg(feature = "beam")]
                        self.record_consumed_port_link_exit(pid, &from);
                    }
                    SelectedSignalFoldService::Progressed
                } else {
                    let source = self
                        .with_resident_mut(pid, |process| {
                            process.take_discarded_resident_signal_fold_with_additional_units(
                                request, 2,
                            )
                        })
                        .and_then(Result::ok);
                    match source {
                        Some(dreamvm_process::ResidentSignalFoldSource::Resident(
                            Signal::PortExit { reason, .. },
                        )) => self.exit_process_from_port_signal(resident_pid, reason),
                        Some(dreamvm_process::ResidentSignalFoldSource::Staged(recipe)) => {
                            let Ok(reason) = recipe.into_abnormal_exit_reason() else {
                                unreachable!(
                                    "the selected abnormal port exit retains its exact reason"
                                )
                            };
                            self.exit_process_owned(resident_pid, Some(reason));
                        }
                        _ => return SelectedSignalFoldService::Retry,
                    }
                    SelectedSignalFoldService::Exited
                }
            }
            ResidentSignalFoldSnapshot::AliasMessage {
                alias,
                from,
                priority,
            } => {
                if self.state().resolve_alias(&alias).as_ref() != Some(resident_pid) {
                    let _ = self.with_resident_mut(pid, |process| {
                        process
                            .take_discarded_resident_signal_fold_with_additional_units(request, 2)
                    });
                    return SelectedSignalFoldService::Progressed;
                }
                let reply_demonitor = match self.prepare_selected_reply_demonitor(pid, &alias) {
                    Ok(reply_demonitor) => reply_demonitor,
                    Err(()) => return SelectedSignalFoldService::Retry,
                };
                let priority = priority && self.state().is_priority_alias(&alias);
                #[cfg(feature = "beam")]
                let outcome = match self.publish_resident_alias_signal_fold_with_marker_scan(
                    pid, request, priority, from,
                ) {
                    Ok(priority_insert_count_units) => ResidentSignalFoldSliceOutcome::Installed {
                        retirement_incident: false,
                        priority_insert_count_units: priority_insert_count_units.unwrap_or(0),
                    },
                    Err(()) => ResidentSignalFoldSliceOutcome::Retry,
                };
                #[cfg(not(feature = "beam"))]
                let outcome = {
                    let Some(encode_fenced) = self.resident_encode_fenced(pid) else {
                        return SelectedSignalFoldService::Retry;
                    };
                    match self.with_resident_mut(pid, |process| {
                        if encode_fenced || process.resident_signal_fold_has_owned_source(request) {
                            process.defer_alias_signal_fold_message(
                                request,
                                priority,
                                from,
                                Vec::new(),
                            )?;
                            return Ok::<Option<u64>, ()>(None);
                        }
                        let (_, priority_insert_count_units) =
                            process.publish_resident_alias_signal_fold(request, priority)?;
                        Ok::<Option<u64>, ()>(Some(priority_insert_count_units))
                    }) {
                        Some(Ok(priority_insert_count_units)) => {
                            ResidentSignalFoldSliceOutcome::Installed {
                                retirement_incident: false,
                                priority_insert_count_units: priority_insert_count_units
                                    .unwrap_or(0),
                            }
                        }
                        Some(Err(())) => ResidentSignalFoldSliceOutcome::Retry,
                        None => ResidentSignalFoldSliceOutcome::Absent,
                    }
                };
                match outcome {
                    ResidentSignalFoldSliceOutcome::Absent
                    | ResidentSignalFoldSliceOutcome::Retry => SelectedSignalFoldService::Retry,
                    ResidentSignalFoldSliceOutcome::Installed {
                        retirement_incident,
                        priority_insert_count_units,
                    } => {
                        self.with_resident_mut(pid, |process| {
                            process.add_signal_count_units(2 + priority_insert_count_units)
                        });
                        if let Some(reply_demonitor) = reply_demonitor
                            && let Err(incident) =
                                self.commit_selected_reply_demonitor(pid, &alias, reply_demonitor)
                        {
                            self.exit_process_with_contained_incident(
                                resident_pid,
                                ExitReason::SystemLimit,
                                incident,
                            );
                            return SelectedSignalFoldService::Exited;
                        }
                        self.state()
                            .consume_selected_reply_alias(&alias, resident_pid);
                        if retirement_incident {
                            self.exit_process(resident_pid, ExitReason::SystemLimit);
                            SelectedSignalFoldService::Exited
                        } else {
                            SelectedSignalFoldService::Progressed
                        }
                    }
                }
            }
        }
    }

    /// Non-local control service fetches one accepted prefix without the
    /// receive helper's debit. A receive-local drain never admits that suffix.
    #[cfg(feature = "beam")]
    fn begin_control_signal_fetch(&mut self, pid: &DreamPid, encode_fenced: bool) {
        if self.resident_execution_kind(pid) != Some(ResidentExecutionKind::Beam)
            || self.has_required_inbox_prefix(pid)
            || !self
                .with_resident(pid, |process| {
                    process
                        .inbox
                        .next_signal_fetches_outer_prefix(encode_fenced)
                })
                .unwrap_or(false)
            || self
                .with_beam_task(pid, |task| {
                    task.interp.has_active_resident_receive_candidate()
                })
                .unwrap_or(false)
        {
            return;
        }
        let Ok(Some(mut lease)) = self.residents.lease_pid(pid) else {
            return;
        };
        let selected = lease
            .with_active_beam_state(|scope| {
                let (_task, _encode_fenced, mut resident) = scope.into_parts();
                resident.begin_control_signal_fetch();
            })
            .is_ok();
        if selected {
            lease.retain_immediate_general_service();
        }
        lease
            .restore_origin()
            .expect("control fetch retains the original resident");
    }

    pub(crate) fn drain_native_process_signals_with_service(
        &mut self,
        resident_pid: &DreamPid,
        allow_selected_system_task_service: bool,
        #[cfg(feature = "beam")] service_progress: Option<&mut bool>,
        #[cfg(feature = "beam")] port_table: Option<&mut dreamvm_port::PortTable>,
        #[cfg(feature = "beam")] deliveries: Option<
            &Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
        >,
    ) -> bool {
        #[cfg(feature = "beam")]
        {
            let mut budget_yield = false;
            self.drain_native_process_signals_with_service_budget(
                resident_pid,
                allow_selected_system_task_service,
                service_progress,
                port_table,
                deliveries,
                None,
                &mut budget_yield,
            )
        }
        #[cfg(not(feature = "beam"))]
        {
            self.drain_native_process_signals_with_service_budget(
                resident_pid,
                allow_selected_system_task_service,
            )
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the signal service boundary keeps policy, destinations, and the invocation budget explicit"
    )]
    fn drain_native_process_signals_with_service_budget(
        &mut self,
        resident_pid: &DreamPid,
        allow_selected_system_task_service: bool,
        #[cfg(feature = "beam")] mut service_progress: Option<&mut bool>,
        #[cfg(feature = "beam")] mut port_table: Option<&mut dreamvm_port::PortTable>,
        #[cfg(feature = "beam")] deliveries: Option<
            &Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
        >,
        #[cfg(feature = "beam")] invocation_limit: Option<dreamvm_process::SignalInvocationLimit>,
        #[cfg(feature = "beam")] budget_yield: &mut bool,
    ) -> bool {
        #[cfg(feature = "beam")]
        if self.gc_source_is_frozen(resident_pid)
            && !self.literal_release_signal_check_complete(resident_pid)
        {
            let terminal = self.resident_has_staged_high_priority_signal(resident_pid)
                || self
                    .with_resident(resident_pid, |process| {
                        process.has_high_priority_signal() || process.has_pending_fatal_exit()
                    })
                    .unwrap_or(false);
            if !terminal {
                return false;
            }
            self.with_gc_seat_mut(resident_pid, |seat| {
                if let Some(pending) = seat.as_mut().and_then(|seat| seat[0].as_mut()) {
                    pending.cancel_source_for_terminal();
                }
            });
        }
        // Complete admitted final release before another arm can join the
        // recipient cohort. Direct kill retains its original resource-free
        // prefix drain; paused payloads then retire with that terminal.
        if !self.settle_suspension_timer_release(resident_pid) {
            return false;
        }
        // Native-only owners have no interpreter system-task service.
        let _ = allow_selected_system_task_service;
        let Some(pid_key) = self.local_pid_key(resident_pid) else {
            return false;
        };
        let Some(resident_pid) = self.resident_pid(resident_pid) else {
            return false;
        };
        let pid = pid_key;
        let mut progressed = false;
        #[cfg(feature = "beam")]
        self.with_resident_mut(pid, |process| {
            process.begin_signal_invocation(invocation_limit)
        });
        #[cfg(feature = "beam")]
        if self.has_required_inbox_prefix(pid)
            && self
                .with_resident(pid, |process| process.inbox.has_pending_direct_kill())
                .unwrap_or(false)
        {
            // A captured Free fetch can normalize kill before its opcode
            // acknowledges completion. Its certified terminal still vetoes
            // bytecode and owns the same ordered signal sources.
            self.cancel_required_inbox_prefix_for_kill(pid);
        }
        #[cfg(feature = "beam")]
        if self
            .with_resident(pid, |process| process.inbox.has_pending_direct_kill())
            .unwrap_or(false)
        {
            // The original rootless receive coordinate cannot execute after
            // kill. Withdraw only that barrier so earlier ordered relationship
            // effects can settle before the fatal signal is consumed.
            self.with_beam_task_mut(pid, |task| {
                task.interp.abort_resident_receive_candidate();
            });
        }
        #[cfg(feature = "beam")]
        match self.advance_target_relationship_trace(&resident_pid, port_table.as_deref_mut()) {
            None => {}
            Some(Ok(false)) => return false,
            Some(Ok(true)) => progressed = true,
            Some(Err(incident)) => {
                self.exit_process_with_contained_incident(
                    &resident_pid,
                    ExitReason::SystemLimit,
                    incident,
                );
                return true;
            }
        }
        #[cfg(feature = "beam")]
        let tracer_scheduler_id = self.selected_tracer_runtime.as_ref().map(|(_, id)| *id);
        #[cfg(feature = "beam")]
        let beam_owner = self.resident_execution_kind(pid) == Some(ResidentExecutionKind::Beam);
        #[cfg(not(feature = "beam"))]
        let beam_owner = false;
        while let Some(encode_fenced) = self.resident_encode_fenced(pid) {
            #[cfg(feature = "beam")]
            if beam_owner
                && self
                    .with_resident(pid, |process| {
                        !process.has_pending_signals()
                            && !process.has_deferred_message_builders()
                            && !process.has_pending_selected_system_tasks()
                            && !process.has_pending_system_code_checks()
                            && !process.has_pending_persistent_literal_release()
                    })
                    .unwrap_or(true)
            {
                break;
            }
            #[cfg(feature = "beam")]
            {
                let state = self
                    .residents
                    .resident_required_inbox_prefix(pid)
                    .ok()
                    .flatten();
                if state.is_some_and(|state| {
                    state.is_ready() || (state.is_pending() && !state.folds_signals())
                }) || (matches!(
                    state,
                    Some(crate::resident_store::RequiredInboxPrefix::Draining {
                        reason: crate::resident_store::RequiredInboxPrefixReason::SelfSnapshot,
                        ..
                    })
                ) && !self
                    .with_resident(pid, |process| process.inbox.has_inner_deferred_message())
                    .unwrap_or(false))
                {
                    break;
                }
            }
            #[cfg(feature = "beam")]
            if self
                .with_beam_task(pid, |task| {
                    task.interp.has_active_resident_receive_candidate()
                })
                .unwrap_or(false)
                && !self.has_required_inbox_prefix(&resident_pid)
                && !self
                    .with_resident(pid, |process| {
                        process.inbox.front_has_high_priority_signal(encode_fenced)
                    })
                    .unwrap_or(false)
            {
                // Every ordinary front consumer can change the physical
                // receive coordinate, including discarded signal placeholders.
                // Resume its original task first; direct kill stays eligible.
                break;
            }
            #[cfg(feature = "beam")]
            if self.resident_execution_kind(pid) == Some(ResidentExecutionKind::Beam)
                && self
                    .with_resident(pid, |process| !process.pending_introspect_is_empty())
                    .unwrap_or(false)
                && !self.resident_has_staged_high_priority_signal(pid)
                && !self
                    .with_resident(pid, |process| {
                        process.has_high_priority_signal() || process.has_pending_fatal_exit()
                    })
                    .unwrap_or(false)
            {
                // The admitted query owns the next observation. Retry its
                // reply before consuming another resident control or payload.
                // Existing terminal signal precedence remains eligible.
                break;
            }
            #[cfg(feature = "beam")]
            {
                // The first counted front may have admitted the cold receipt
                // during the preceding iteration. Bind the same Task limit
                // lazily, then test the post-signal boundary before another
                // eligible front is consumed.
                if self
                    .with_resident_mut(pid, |process| {
                        process.begin_signal_invocation(invocation_limit);
                        process.signal_invocation_yield(
                            process.has_pending_signals(),
                            process.inbox.has_private_receive_candidate(),
                        )
                    })
                    .unwrap_or(false)
                {
                    *budget_yield = true;
                    break;
                }
            }
            // A socket can be handed to a Rust host, lifecycle-only process, or
            // fiber. Those owners have no Dispatcher slot, so advance the same
            // arrival-positioned HTTP charlist builder here. One invocation
            // performs at most one bounded slice; the scheduler wrapper
            // re-publishes a wake while construction remains.
            #[cfg(feature = "beam")]
            match self.drive_selected_deferred_message(pid) {
                DeferredMessageSliceOutcome::Absent => {}
                DeferredMessageSliceOutcome::Retry => break,
                DeferredMessageSliceOutcome::Yielded {
                    retirement_incident,
                }
                | DeferredMessageSliceOutcome::Installed {
                    retirement_incident,
                    ..
                } => {
                    progressed = true;
                    if let Some(progress) = service_progress.as_deref_mut() {
                        *progress = true;
                    }
                    if retirement_incident {
                        tracing::error!(
                            target: "dreamvm_sched::http_delivery",
                            "deferred HTTP build committed after contained root retirement"
                        );
                    }
                    break;
                }
            }

            #[cfg(feature = "beam")]
            if self
                .with_resident(pid, |process| {
                    process.next_signal_is_selected_message_queue_conversion(encode_fenced)
                })
                .unwrap_or(false)
            {
                if !allow_selected_system_task_service {
                    break;
                }
                let step = self.with_resident_mut(pid, |process| {
                    process.next_message_queue_data_conversion_step(encode_fenced)
                });
                match step.flatten() {
                    None | Some(dreamvm_process::MessageQueueDataConversionStep::Retry) => break,
                    Some(dreamvm_process::MessageQueueDataConversionStep::Finished)
                    | Some(dreamvm_process::MessageQueueDataConversionStep::Advanced) => {
                        progressed = true;
                        if let Some(progress) = service_progress.as_deref_mut() {
                            *progress = true;
                        }
                        continue;
                    }
                    Some(dreamvm_process::MessageQueueDataConversionStep::BudgetYield) => {
                        progressed = true;
                        if let Some(progress) = service_progress.as_deref_mut() {
                            *progress = true;
                        }
                        *budget_yield = true;
                        break;
                    }
                    Some(dreamvm_process::MessageQueueDataConversionStep::Copy {
                        scan: _,
                        candidate,
                    }) => match self.copy_message_queue_data_conversion_candidate(pid, candidate) {
                        MessageQueueDataConversionCopyOutcome::Committed => {
                            progressed = true;
                            if let Some(progress) = service_progress.as_deref_mut() {
                                *progress = true;
                            }
                            continue;
                        }
                        MessageQueueDataConversionCopyOutcome::Finished => {
                            progressed = true;
                            if let Some(progress) = service_progress.as_deref_mut() {
                                *progress = true;
                            }
                            continue;
                        }
                        MessageQueueDataConversionCopyOutcome::BudgetYield => {
                            progressed = true;
                            if let Some(progress) = service_progress.as_deref_mut() {
                                *progress = true;
                            }
                            *budget_yield = true;
                            break;
                        }
                        MessageQueueDataConversionCopyOutcome::Retry => break,
                    },
                }
            }

            #[cfg(feature = "beam")]
            {
                if self.has_required_inbox_prefix(pid)
                    && !self
                        .with_resident(pid, |process| {
                            process.inbox.next_signal_is_private(encode_fenced)
                        })
                        .unwrap_or(false)
                {
                    break;
                }
                if matches!(
                    self.residents
                        .resident_required_inbox_prefix(pid)
                        .ok()
                        .flatten(),
                    Some(crate::resident_store::RequiredInboxPrefix::Draining {
                        reason: crate::resident_store::RequiredInboxPrefixReason::SelfSnapshot,
                        ..
                    })
                ) && !self
                    .with_resident(pid, |process| {
                        process.inbox.next_signal_is_inner_data(encode_fenced)
                    })
                    .unwrap_or(false)
                {
                    break;
                }
                self.begin_control_signal_fetch(pid, encode_fenced);
            }

            #[cfg(feature = "beam")]
            if beam_owner {
                match self.with_resident_mut(pid, |process| {
                    process.try_fold_selected_scalar_relationship(encode_fenced)
                }) {
                    Some(Ok(true)) => {
                        progressed = true;
                        if let Some(progress) = service_progress.as_deref_mut() {
                            *progress = true;
                        }
                        continue;
                    }
                    Some(Ok(false)) => {}
                    Some(Err(())) | None => break,
                }
            }

            // New BEAM folds have no retained owner that can block an earlier
            // control admission. Reuse the original fold before native-only
            // service probes. Retained/trace holders keep the original order.
            #[cfg(feature = "beam")]
            let fold_already_probed = beam_owner
                && self
                    .with_resident(pid, |process| {
                        !process.has_selected_receive_trace_holder()
                            && process.resident_signal_fold_request().is_none()
                    })
                    .unwrap_or(false);
            #[cfg(not(feature = "beam"))]
            let fold_already_probed = false;
            if fold_already_probed {
                match self.drive_next_selected_signal_fold(pid, &resident_pid, beam_owner) {
                    SelectedSignalFoldService::Absent => {}
                    SelectedSignalFoldService::Retry => break,
                    SelectedSignalFoldService::Progressed => {
                        progressed = true;
                        #[cfg(feature = "beam")]
                        if let Some(progress) = service_progress.as_deref_mut() {
                            *progress = true;
                        }
                        continue;
                    }
                    SelectedSignalFoldService::Exited => {
                        progressed = true;
                        break;
                    }
                }
            }

            #[cfg(feature = "beam")]
            if allow_selected_system_task_service
                && matches!(
                    self.resident_execution_kind(pid),
                    Some(ResidentExecutionKind::RustHost | ResidentExecutionKind::Fiber)
                )
                && self
                    .with_resident(pid, |process| {
                        process.has_pending_system_code_checks()
                            && process.has_pending_internal_system_code_checks()
                    })
                    .unwrap_or(false)
            {
                match self.complete_native_internal_code_checks(pid) {
                    SelectedSystemTaskService::Completed => {
                        progressed = true;
                        continue;
                    }
                    SelectedSystemTaskService::Retry => break,
                    SelectedSystemTaskService::Contained(incident) => {
                        self.exit_process_with_contained_incident(
                            &resident_pid,
                            ExitReason::SystemLimit,
                            incident,
                        );
                        break;
                    }
                }
            }

            #[cfg(feature = "beam")]
            if allow_selected_system_task_service
                && matches!(
                    self.resident_execution_kind(pid),
                    Some(ResidentExecutionKind::Taskless | ResidentExecutionKind::RustHost)
                )
                && !self.literal_release_signal_check_complete(pid)
            {
                let (system_task_pending, introspect_pending, literal_pending) = self
                    .with_resident(pid, |process| {
                        (
                            process.has_pending_system_gc()
                                || process.has_pending_system_code_checks(),
                            !process.pending_introspect_is_empty(),
                            process.has_pending_persistent_literal_release(),
                        )
                    })
                    .unwrap_or((false, false, false));
                if literal_pending {
                    match self.complete_native_persistent_literal_release_with_ports(
                        pid,
                        port_table.as_deref_mut(),
                    ) {
                        Ok(true) => {
                            progressed = true;
                            continue;
                        }
                        Ok(false) => {}
                        Err(()) => break,
                    }
                }
                if system_task_pending
                    && self.resident_execution_kind(pid) == Some(ResidentExecutionKind::Taskless)
                {
                    progressed = true;
                    match self.complete_taskless_selected_system_tasks_with_ports(
                        pid,
                        port_table.as_deref_mut(),
                    ) {
                        SelectedSystemTaskService::Completed => continue,
                        SelectedSystemTaskService::Retry => break,
                        SelectedSystemTaskService::Contained(incident) => {
                            self.exit_process_with_contained_incident(
                                &resident_pid,
                                ExitReason::SystemLimit,
                                incident,
                            );
                            break;
                        }
                    }
                }
                if introspect_pending {
                    progressed = true;
                    let completion = match self.resident_execution_kind(pid) {
                        Some(ResidentExecutionKind::RustHost) => {
                            self.complete_rust_host_selected_introspect(pid, port_table.as_deref())
                        }
                        _ => self.complete_taskless_selected_introspect(pid, port_table.as_deref()),
                    };
                    match completion {
                        Ok(true) => continue,
                        Ok(false) => {}
                        Err(SelectedIntrospectTargetBuildFailure::Retry) => break,
                        Err(SelectedIntrospectTargetBuildFailure::Fatal) => {
                            self.exit_process(&resident_pid, ExitReason::SystemLimit);
                            break;
                        }
                        Err(SelectedIntrospectTargetBuildFailure::Contained(incident)) => {
                            self.exit_process_with_contained_incident(
                                &resident_pid,
                                ExitReason::SystemLimit,
                                incident,
                            );
                            break;
                        }
                    }
                }
            }
            #[cfg(feature = "beam")]
            if matches!(
                self.resident_execution_kind(pid),
                Some(
                    ResidentExecutionKind::Beam
                        | ResidentExecutionKind::Taskless
                        | ResidentExecutionKind::RustHost
                )
            ) && self
                .with_resident(pid, |process| {
                    process.next_signal_is_selected_introspect_request(encode_fenced)
                })
                .unwrap_or(false)
            {
                if !allow_selected_system_task_service {
                    break;
                }
                let signal_count_receipt_needed = self
                    .with_resident(pid, |process| {
                        process
                            .inbox
                            .next_signal_needs_otp_count_receipt(encode_fenced)
                    })
                    .unwrap_or(false);
                if signal_count_receipt_needed
                    && self
                        .with_resident_mut(pid, |process| process.try_prepare_signal_count_units())
                        .is_none_or(|result| result.is_err())
                {
                    // Keep the exact PROCESS_INFO request in its arrival slot
                    // until its shared signal-fold receipt is admitted.
                    break;
                }
                match self.with_resident_owner(|owner| {
                    ResidentCallbackContext::admit_next_selected_introspect_with_fence(
                        owner,
                        pid,
                        encode_fenced,
                    )
                }) {
                    dreamvm_process::SelectedSignalAdmission::Accepted => {
                        self.with_resident_mut(pid, |process| process.add_signal_count_units(1));
                        progressed = true;
                        if let Some(progress) = service_progress.as_deref_mut() {
                            *progress = true;
                        }
                    }
                    dreamvm_process::SelectedSignalAdmission::NotFront => {
                        unreachable!("the resident request probe retains the boxed front")
                    }
                    dreamvm_process::SelectedSignalAdmission::Retry
                    | dreamvm_process::SelectedSignalAdmission::Exiting => {}
                }
                break;
            }
            #[cfg(feature = "beam")]
            if self
                .with_resident(pid, |process| {
                    process.next_signal_is_selected_internal_system_task(encode_fenced)
                })
                .unwrap_or(false)
            {
                if !allow_selected_system_task_service {
                    break;
                }
                if self.resident_execution_kind(pid) == Some(ResidentExecutionKind::Beam) {
                    let key = LocalPidKey::validated(self.state.identity_domain(), &resident_pid)
                        .expect("the parked code-check target belongs to this VM");
                    let Some(mut lease) = self
                        .residents
                        .lease_pid(&resident_pid)
                        .expect("the parked code-check target retains its exact owner")
                    else {
                        break;
                    };
                    let admission = lease.with_exact_resident(|resident, _heap| {
                        let (process, metadata) = resident.split();
                        let current = CurrentResident::new(
                            &resident_pid,
                            &key,
                            self.state.identity_domain(),
                            process,
                        );
                        let mut context = ResidentCallbackContext {
                            state: &mut self.state,
                            residents: ResidentAccess::CurrentMetadata { metadata },
                            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                            pending_selected_timer_delivery: None,
                        };
                        ResidentOps::with_callbacks(
                            &mut context,
                            &ResidentCallbackContext::CALLBACKS,
                            Some(current),
                            |residents| {
                                residents.admit_next_selected_internal_system_task(
                                    &resident_pid,
                                    encode_fenced,
                                )
                            },
                        )
                    });
                    lease
                        .restore_origin()
                        .expect("parked code-check admission restores its exact membership");
                    match admission {
                        dreamvm_process::SelectedSignalAdmission::Accepted => {
                            progressed = true;
                            if let Some(progress) = service_progress.as_deref_mut() {
                                *progress = true;
                            }
                        }
                        dreamvm_process::SelectedSignalAdmission::NotFront => {
                            unreachable!("the internal system-task probe retains its boxed front")
                        }
                        dreamvm_process::SelectedSignalAdmission::Retry
                        | dreamvm_process::SelectedSignalAdmission::Exiting => {}
                    }
                    break;
                }
                let accepted = self
                    .with_resident_mut(pid, |process| {
                        if process.try_reserve_selected_internal_system_task().is_err() {
                            return false;
                        }
                        process.commit_next_selected_internal_system_task(encode_fenced)
                    })
                    .unwrap_or(false);
                if !accepted {
                    break;
                }
                progressed = true;
                if self.literal_release_signal_check_complete(pid) {
                    // The CLA unread scan and semantic check belong to this
                    // outer signal pass. Finish its selected signal suffix
                    // before allowing the retained Major/Old continuation.
                    continue;
                }
                match self.complete_native_persistent_literal_release_with_ports(
                    pid,
                    port_table.as_deref_mut(),
                ) {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(()) => break,
                }
                let completion =
                    if self.resident_execution_kind(pid) == Some(ResidentExecutionKind::Taskless) {
                        self.complete_taskless_selected_system_tasks_with_ports(
                            pid,
                            port_table.as_deref_mut(),
                        )
                    } else {
                        self.complete_native_internal_code_checks(pid)
                    };
                match completion {
                    SelectedSystemTaskService::Completed => continue,
                    SelectedSystemTaskService::Retry => break,
                    SelectedSystemTaskService::Contained(incident) => {
                        self.exit_process_with_contained_incident(
                            &resident_pid,
                            ExitReason::SystemLimit,
                            incident,
                        );
                        break;
                    }
                }
            }

            if let Some(has_registered_name) = self
                .with_resident(pid, |process| {
                    process.next_signal_selected_monitor_has_registered_name(encode_fenced)
                })
                .flatten()
                && self
                    .with_resident_mut(pid, |process| {
                        process.try_reserve_selected_process_monitor_target(has_registered_name)
                    })
                    .is_none_or(|reservation| reservation.is_err())
            {
                break;
            }

            match if fold_already_probed {
                SelectedSignalFoldService::Absent
            } else {
                self.drive_next_selected_signal_fold(pid, &resident_pid, beam_owner)
            } {
                SelectedSignalFoldService::Absent => {}
                SelectedSignalFoldService::Retry => break,
                SelectedSignalFoldService::Progressed => {
                    progressed = true;
                    #[cfg(feature = "beam")]
                    if let Some(progress) = service_progress.as_deref_mut() {
                        *progress = true;
                    }
                    continue;
                }
                SelectedSignalFoldService::Exited => {
                    progressed = true;
                    break;
                }
            }

            #[cfg(feature = "beam")]
            let selected_trace_change_front = self
                .with_resident(pid, |process| {
                    process
                        .inbox
                        .next_signal_is_selected_trace_change(encode_fenced)
                })
                .unwrap_or(false);
            #[cfg(feature = "beam")]
            if selected_trace_change_front
                && self
                    .with_beam_task_mut(pid, |task| {
                        matches!(task.pending_resident_materialization.as_ref(),
                        Some(crate::task::PendingResidentMaterialization::RootlessTrace(pending))
                            if pending.relationship_call.is_some())
                    })
                    .unwrap_or(false)
            {
                // PID trace/3 takes target MAIN in OTP-29.0.5. It cannot mutate
                // this source while its original link BIF is awaiting callbacks.
                break;
            }

            #[cfg(feature = "beam")]
            let trace_signal_count_receipt_needed = selected_trace_change_front
                && self
                    .with_resident(pid, |process| {
                        process
                            .inbox
                            .next_signal_needs_otp_count_receipt(encode_fenced)
                    })
                    .unwrap_or(false);
            #[cfg(feature = "beam")]
            if trace_signal_count_receipt_needed
                && self
                    .with_resident_mut(pid, |process| process.try_prepare_signal_count_units())
                    .is_none_or(|result| result.is_err())
            {
                // Trace mutation may remove the signal only after the shared
                // raw-count receipt has been admitted.
                break;
            }

            #[cfg(feature = "beam")]
            if let Some((snapshot, admission, mut retained_probe)) = self
                .with_resident_mut(pid, |process| {
                    process
                        .inbox
                        .take_next_selected_trace_change_probe(encode_fenced)
                })
                .flatten()
            {
                let mut first = None;
                let mut preparation_failure = None;
                let port_subject =
                    matches!(snapshot.target, dreamvm_error::YieldingTraceTarget::Port(_));
                if port_subject {
                    // OTP-29.0.5 start_trace probes enabled under the Port lock.
                    // The same Home head therefore owns probe, callback and
                    // final mutation, not merely a pre-callback observation.
                    self.with_resident_mut(pid, |process| {
                        process.inbox.restore_next_selected_trace_change_probe(
                            encode_fenced,
                            retained_probe.take(),
                        );
                    })
                    .expect("same actor retains the original front request");
                    match self.transfer_selected_port_trace_change_home(
                        &resident_pid,
                        port_table.as_deref(),
                        &snapshot,
                    ) {
                        Ok(accepted) => {
                            if let Some(admission) = admission {
                                retain_first_panic(admission.retire(), &mut first);
                            }
                            retain_first_panic(
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    drop(snapshot)
                                })),
                                &mut first,
                            );
                            if let Some(incident) = first {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                            progressed = true;
                            if accepted {
                                continue;
                            }
                            break;
                        }
                        Err(outcome) => preparation_failure = Some(outcome),
                    }
                }
                if !port_subject && admission.is_some() && retained_probe.is_none() {
                    match self.prepare_selected_trace_change_probe(&resident_pid, &snapshot) {
                        Ok(probe) => retained_probe = probe,
                        Err(outcome) => preparation_failure = Some(outcome),
                    }
                }
                let settlement = if let Some(outcome) = preparation_failure {
                    Some((outcome, None))
                } else if let Some(admission) = admission.as_ref() {
                    match retained_probe.as_mut() {
                        None => None,
                        Some(probe) => match self.advance_selected_trace_change_probe(
                            &resident_pid,
                            &snapshot,
                            admission,
                            probe,
                        ) {
                            Ok(Ok(SelectedTraceProbeStep::Advanced)) => {
                                if let Some(progress) = service_progress.as_deref_mut() {
                                    *progress = true;
                                }
                                None
                            }
                            Ok(Ok(SelectedTraceProbeStep::Retry)) => None,
                            Ok(Ok(SelectedTraceProbeStep::Ready)) => self
                                .settle_selected_owner_trace_change(
                                    &resident_pid,
                                    &snapshot,
                                    port_table.as_deref(),
                                    Some(admission),
                                    Some(probe),
                                    None,
                                ),
                            Ok(Err(outcome)) => Some((outcome, None)),
                            Err(incident) => Some((
                                dreamvm_error::SelectedTraceChangeOutcome::Retired,
                                Some(incident),
                            )),
                        },
                    }
                } else {
                    self.settle_selected_owner_trace_change(
                        &resident_pid,
                        &snapshot,
                        port_table.as_deref(),
                        None,
                        None,
                        None,
                    )
                };
                if !port_subject {
                    self.with_resident_mut(pid, |process| {
                        process.inbox.restore_next_selected_trace_change_probe(
                            encode_fenced,
                            retained_probe.take(),
                        );
                    })
                    .expect("the target service retains its resident owner");
                }
                if let Some(admission) = admission {
                    retain_first_panic(admission.retire(), &mut first);
                }
                let Some((outcome, incident)) = settlement else {
                    retain_first_panic(
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(snapshot))),
                        &mut first,
                    );
                    if let Some(incident) = first {
                        self.exit_process_with_contained_incident(
                            &resident_pid,
                            ExitReason::SystemLimit,
                            incident,
                        );
                    }
                    progressed = true;
                    break;
                };
                if let Some(incident) = incident {
                    retain_first_panic(Err(incident), &mut first);
                }

                let signal = self
                    .with_resident_mut(pid, |process| process.next_signal(encode_fenced))
                    .flatten()
                    .expect("the target transaction retains its exact front request");
                let signal_outer_count_units = signal.otp_selected_outer_count_units();
                let Signal::SelectedTraceChange { request: transfer } = signal else {
                    unreachable!("target-owner settlement cannot replace its arrival slot")
                };
                if signal_outer_count_units != 0 {
                    self.with_resident_mut(pid, |process| {
                        process.add_signal_count_units(signal_outer_count_units)
                    });
                }
                // Both resident visits and the registry guard have ended.
                // Retire owned tracer state before waking its unique caller.
                let dreamvm_process::SelectedTraceChangeRequest {
                    request,
                    session,
                    admission,
                    probe,
                    ack,
                } = transfer;
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(request))),
                    &mut first,
                );
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(session))),
                    &mut first,
                );
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(snapshot))),
                    &mut first,
                );
                if let Some(probe) = probe {
                    retain_first_panic(probe.retire(), &mut first);
                }
                if let Some(admission) = admission {
                    retain_first_panic(admission.retire(), &mut first);
                }
                let outcome = if first.is_some() {
                    dreamvm_error::SelectedTraceChangeOutcome::Retired
                } else {
                    outcome
                };
                retain_first_panic(
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        ack.complete(outcome)
                    })),
                    &mut first,
                );
                if let Some(incident) = first {
                    tracing::error!(
                        target: "dreamvm_sched::trace_change",
                        "target trace settlement contains a retirement or acknowledgement incident"
                    );
                    crate::host_attachment::retire_panic_contained(incident);
                }
                progressed = true;
                continue;
            }

            let link_snapshot = match self.with_resident(pid, |process| {
                process
                    .inbox
                    .next_signal_selected_link_source(encode_fenced)
            }) {
                Some(Ok(snapshot)) => snapshot,
                Some(Err(_)) => break,
                None => None,
            };

            if link_snapshot.is_some()
                && self
                    .with_resident_mut(pid, |process| process.try_reserve_selected_process_link())
                    .is_none_or(|reservation| reservation.is_err())
            {
                break;
            }
            #[cfg(not(feature = "beam"))]
            if link_snapshot
                .as_ref()
                .is_some_and(|(_, inheritance)| inheritance.is_some())
            {
                break;
            }
            // Keep the unlink front and its correlation intact until its
            // exact local acknowledgement carrier has been admitted. Remote
            // acknowledgements belong to the distribution connection, which
            // emits them before admitting the inbound unlink event.

            let unlink_snapshot = self
                .with_resident(pid, |process| {
                    process
                        .inbox
                        .next_signal_selected_unlink_source(encode_fenced)
                })
                .flatten();
            let prepared_unlink_ack = if let Some((from, id)) = unlink_snapshot.as_ref() {
                if from.local_parts(self.state().identity_domain()).is_some() {
                    match self.state_mut().prepare_resident_delivery_route(from) {
                        Ok(Some(route)) => {
                            match route.prepare_dist_unlink_ack(resident_pid.clone(), *id) {
                                Ok(delivery) => Some(delivery),
                                Err(_) => break,
                            }
                        }
                        Ok(None) => None,
                        Err(()) => break,
                    }
                } else {
                    None
                }
            } else {
                None
            };
            #[cfg(not(feature = "beam"))]
            drop(unlink_snapshot);
            #[cfg(feature = "beam")]
            let trace_vm = if link_snapshot.is_some() || unlink_snapshot.is_some() {
                self.vm_registries.clone()
            } else {
                None
            };
            #[cfg(feature = "beam")]
            let mut trace_sessions = trace_vm.as_ref().map(|vm| vm.trace_write());
            #[cfg(feature = "beam")]
            let prepared_inheritance = if let Some(inheritance) = link_snapshot
                .as_ref()
                .and_then(|(_, inheritance)| inheritance.as_ref())
            {
                let Some(sessions) = trace_sessions.as_mut() else {
                    break;
                };
                match sessions.prepare_selected_link_trace_target(&resident_pid, inheritance) {
                    Ok(prepared) => Some(prepared),
                    Err(dreamvm_trace::registry::SelectedTraceePublicationRejection::IdentityExhausted) => {
                        // A finite identity namespace cannot recover by retrying
                        // this same front. Release the registry before terminal work.
                        drop(trace_sessions);
                        self.exit_process(&resident_pid, ExitReason::SystemLimit);
                        progressed = true;
                        break;
                    }
                    Err(_) => break,
                }
            } else {
                None
            };
            #[cfg(feature = "beam")]
            let prepared_target_trace = {
                use dreamvm_process::inbox::ResidentRelationshipTraceOperation as Operation;
                let event = if let Some((from, _)) = link_snapshot.as_ref() {
                    (!self
                        .with_resident(pid, |process| process.selected_process_link_state(from).0)
                        .unwrap_or(false))
                    .then_some((from, Operation::GettingLinked))
                } else if let Some((from, _)) = unlink_snapshot.as_ref() {
                    (self
                        .with_resident(pid, |process| process.selected_process_link_state(from))
                        .unwrap_or((false, false))
                        == (true, false))
                        .then_some((from, Operation::GettingUnlinked))
                } else {
                    None
                };
                match (event, trace_sessions.as_ref()) {
                    (Some((from, operation)), Some(sessions)) => {
                        let routes;
                        let selected_routes = match prepared_inheritance.as_ref() {
                            Some(prepared) => prepared.routes(),
                            None => {
                                routes = match sessions.selected_proc_routes(&resident_pid) {
                                    Ok(routes) => routes,
                                    Err(_) => break,
                                };
                                &routes
                            }
                        };
                        match prepare_selected_relationship_trace(
                            &mut self.state,
                            port_table.as_deref_mut(),
                            &resident_pid,
                            selected_routes,
                            operation,
                            from,
                            None,
                            tracer_scheduler_id,
                            self.host_op_router
                                .as_ref()
                                .map(|router| router.senders.as_slice()),
                        ) {
                            Ok(prepared) => Some(prepared),
                            Err(()) => break,
                        }
                    }
                    _ => None,
                }
            };
            #[cfg(feature = "beam")]
            let target_trace_deferred = prepared_target_trace
                .as_ref()
                .is_some_and(|trace| trace.needs_postlease());
            #[cfg(feature = "beam")]
            if target_trace_deferred
                && self
                    .nominate_pending_resident_service(&resident_pid, 0, dreamvm_timer::now_ms())
                    .is_err()
            {
                drop(trace_sessions);
                if let Some(trace) = prepared_target_trace
                    && let Err(incident) = trace.retire()
                {
                    self.exit_process_with_contained_incident(
                        &resident_pid,
                        ExitReason::SystemLimit,
                        incident,
                    );
                    progressed = true;
                }
                break;
            }
            let prepared_save_calls = match self.with_resident_mut(pid, |process| {
                let Some(Some(depth)) = process.inbox.next_signal_process_flag_depth(encode_fenced)
                else {
                    return Ok(None);
                };
                if matches!(
                    process.status,
                    ProcessStatus::Exiting(_) | ProcessStatus::Exited
                ) {
                    return Ok(None);
                }
                prepare_save_calls_history(process, depth).map(|calls| Some((depth, calls)))
            }) {
                Some(Ok(prepared)) => prepared,
                Some(Err(())) | None => break,
            };
            let needs_signal_count_receipt = self
                .with_resident(pid, |process| {
                    process
                        .inbox
                        .next_signal_needs_otp_count_receipt(encode_fenced)
                })
                .unwrap_or(false);
            if needs_signal_count_receipt
                && self
                    .with_resident_mut(pid, |process| process.try_prepare_signal_count_units())
                    .is_none_or(|result| result.is_err())
            {
                // The source still occupies its original inbox slot. Retry
                // admission before removal or any externally visible effect.
                break;
            }
            let selected_system_task_kind = self
                .with_resident(pid, |process| {
                    process
                        .inbox
                        .next_signal_selected_system_task_kind(encode_fenced)
                })
                .flatten();
            if let Some(kind) = &selected_system_task_kind
                && self
                    .with_resident_mut(pid, |process| {
                        process.try_reserve_selected_taskless_system_task(kind)
                    })
                    .is_none_or(|result| result.is_err())
            {
                // Keep the original RPC signal in its slot until its pending
                // task destination has exact capacity.
                break;
            }
            let signal = self
                .with_resident_mut(pid, |process| process.next_signal(encode_fenced))
                .flatten();
            let Some(signal) = signal else { break };
            let signal_outer_count_units = signal.otp_selected_outer_count_units();
            debug_assert_eq!(
                signal_outer_count_units != 0,
                needs_signal_count_receipt,
                "the preadmitted signal source remains at the original front"
            );
            progressed = true;
            #[cfg(feature = "beam")]
            if let Some(progress) = service_progress.as_deref_mut() {
                *progress = true;
            }
            match signal {
                Signal::Exit {
                    reason, link_exit, ..
                } => {
                    assert!(
                        reason.is_kill() && !link_exit,
                        "only direct kill bypasses the selected arrival-ordered fold"
                    );
                    // handle_exit_signal contributes its entry and terminating
                    // exit units, followed by the incoming-signal arm unit.
                    self.with_resident_mut(pid, |process| {
                        process.add_signal_count_units(signal_outer_count_units + 2)
                    });
                    self.retain_selected_signal_exit_for_scheduler(&resident_pid, reason);
                    break;
                }

                Signal::Down { .. }
                | Signal::TimeOffsetChange { .. }
                | Signal::PortExit { .. }
                | Signal::AliasMsg { .. }
                | Signal::ResidentSignalFold { .. } => {
                    unreachable!("selected term-bearing signals are retained by the owner fold")
                }
                Signal::Monitor {
                    ref_id,
                    by,
                    registered_name,
                } => {
                    // Distribution ingress has already classified remote
                    // relationship sources. Retain that external provenance;
                    // only the resident target needs this kernel's authority.
                    self.with_resident_mut(pid, |process| {
                        process.record_incoming_monitor(ref_id, by, registered_name);
                        // OTP's monitor arm adds two units before the common
                        // incoming-signal arm unit.
                        process.add_signal_count_units(signal_outer_count_units + 2);
                    });
                }
                Signal::Demonitor { ref_id } => {
                    self.with_resident_mut(pid, |process| {
                        let removed = process.remove_incoming_monitor(&ref_id);
                        // A process demonitor adds one arm unit, one more when
                        // it also removes the matching target monitor, and the
                        // common incoming-signal arm unit.
                        process.add_signal_count_units(
                            signal_outer_count_units + 1 + if removed { 1 } else { 0 },
                        );
                    });
                }
                Signal::Link { from, .. } => {
                    #[cfg(feature = "beam")]
                    let trace_route_published = prepared_inheritance.as_ref().is_some_and(
                        dreamvm_trace::registry::PreparedSelectedLinkTraceTarget::has_changes,
                    );
                    #[cfg(feature = "beam")]
                    let retired_inheritance = if let Some(prepared) = prepared_inheritance {
                        let (flags, retired) = trace_sessions
                            .as_mut()
                            .expect("inherited trace rows retain their registry guard")
                            .commit_selected_link_trace_target(resident_pid.clone(), prepared);
                        self.with_resident_mut(pid, |process| process.flags.trace_flags = flags);
                        Some(retired)
                    } else {
                        None
                    };
                    self.with_resident_mut(pid, |process| {
                        process.rare_mut().links.insert(from);
                        process.add_signal_count_units(signal_outer_count_units);
                    });
                    #[cfg(feature = "beam")]
                    {
                        drop(trace_sessions.take());
                        if trace_route_published
                            && let Some(barrier) = self.state.trace_code_barrier()
                        {
                            barrier();
                        }
                        if let Some(prepared) = prepared_target_trace {
                            let publication = if target_trace_deferred {
                                let mut source = Some(prepared);
                                match self
                                    .residents
                                    .retain_pending_relationship_trace(&resident_pid, &mut source)
                                {
                                    Ok(()) => Ok(()),
                                    Err(error) => {
                                        let mut first =
                                            Some(Box::new(error)
                                                as crate::host_attachment::HostPanic);
                                        if let Some(source) = source {
                                            retain_first_panic(source.retire(), &mut first);
                                        }
                                        Err(first.expect("attachment failure owns its incident"))
                                    }
                                }
                            } else {
                                self.with_resident_owner(|owner| {
                                    publish_selected_relationship_trace(
                                        owner,
                                        port_table.as_deref_mut(),
                                        prepared,
                                    )
                                })
                            };
                            if let Err(incident) = publication {
                                self.exit_process_with_contained_incident(
                                    &resident_pid,
                                    ExitReason::SystemLimit,
                                    incident,
                                );
                                break;
                            }
                        }
                        if let Err(incident) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                drop(retired_inheritance)
                            }))
                        {
                            self.exit_process_with_contained_incident(
                                &resident_pid,
                                ExitReason::SystemLimit,
                                incident,
                            );
                            break;
                        }
                        if target_trace_deferred {
                            break;
                        }
                    }
                }
                Signal::Unlink { from, id } => {
                    #[cfg(feature = "beam")]
                    {
                        drop(trace_sessions.take());
                        if let Some(prepared) = prepared_target_trace {
                            let publication = if target_trace_deferred {
                                let mut source = Some(prepared);
                                match self
                                    .residents
                                    .retain_pending_relationship_trace(&resident_pid, &mut source)
                                {
                                    Ok(()) => Ok(()),
                                    Err(error) => {
                                        let mut first =
                                            Some(Box::new(error)
                                                as crate::host_attachment::HostPanic);
                                        if let Some(source) = source {
                                            retain_first_panic(source.retire(), &mut first);
                                        }
                                        Err(first.expect("attachment failure owns its incident"))
                                    }
                                }
                            } else {
                                self.with_resident_owner(|owner| {
                                    publish_selected_relationship_trace(
                                        owner,
                                        port_table.as_deref_mut(),
                                        prepared,
                                    )
                                })
                            };
                            if let Err(incident) = publication {
                                self.exit_process_with_contained_incident(
                                    &resident_pid,
                                    ExitReason::SystemLimit,
                                    incident,
                                );
                                break;
                            }
                        }
                    }
                    let unlinking_back = self
                        .with_resident(pid, |process| {
                            process
                                .rare_opt()
                                .is_some_and(|rare| rare.links_unlinking.contains_key(&from))
                        })
                        .unwrap_or(false);
                    let distributed = from.local_parts(self.state().identity_domain()).is_none();
                    let mut unlinked = false;
                    if !unlinking_back {
                        self.with_resident_mut(pid, |process| {
                            if let Some(rare) = process.rare_opt_mut() {
                                unlinked = rare.links.remove(&from);
                                rare.priority_links.remove(&from);
                            }
                        });
                    }
                    // OTP's distributed unlink always charges its ack and
                    // adds eight units when it removes the active link. A
                    // local unlink adds four only for that removal. Both
                    // paths also receive the common arm unit.
                    self.with_resident_mut(pid, |process| {
                        let units = signal_outer_count_units
                            + if distributed {
                                1 + if unlinked { 8 } else { 0 }
                            } else if unlinked {
                                4
                            } else {
                                0
                            };
                        process.add_signal_count_units(units);
                    });

                    {
                        let _ = id;
                        if let Some(delivery) = prepared_unlink_ack {
                            let publication = self.with_resident_owner(|owner| {
                                dreamvm_process::commit_prepared_resident_signal_delivery(
                                    owner, delivery,
                                )
                            });
                            if let Err(incident) = publication {
                                self.exit_process_with_contained_incident(
                                    &resident_pid,
                                    ExitReason::SystemLimit,
                                    incident,
                                );
                                break;
                            }
                        }
                        #[cfg(feature = "beam")]
                        if target_trace_deferred {
                            break;
                        }
                        continue;
                    }
                }
                Signal::UnlinkAck { from, id } => {
                    let distributed = from.local_parts(self.state().identity_domain()).is_none();
                    let matched = self
                        .with_resident_mut(pid, |process| {
                            let pending_id = process
                                .rare_opt()
                                .and_then(|rare| rare.links_unlinking.get(&from).copied());
                            if pending_id == Some(id) {
                                let rare = process.rare_mut();
                                rare.links.remove(&from);
                                rare.links_unlinking.remove(&from);
                                rare.priority_links.remove(&from);
                                true
                            } else {
                                false
                            }
                        })
                        .unwrap_or(false);
                    // A matching ordinary acknowledgement adds four units;
                    // a distributed match adds eight. Every accepted
                    // acknowledgement gets the outer unit.
                    self.with_resident_mut(pid, |process| {
                        process.add_signal_count_units(
                            signal_outer_count_units
                                + if matched {
                                    if distributed { 8 } else { 4 }
                                } else {
                                    0
                                },
                        );
                    });
                }
                #[cfg(feature = "beam")]
                Signal::SystemTask {
                    request_id,
                    requester,
                    kind,
                } => {
                    match self.serve_taskless_system_task(
                        pid,
                        requester,
                        request_id,
                        kind,
                        allow_selected_system_task_service,
                        signal_outer_count_units,
                        port_table.as_deref_mut(),
                    ) {
                        SelectedSystemTaskService::Completed => {}
                        SelectedSystemTaskService::Retry => break,
                        SelectedSystemTaskService::Contained(incident) => {
                            self.exit_process_with_contained_incident(
                                &resident_pid,
                                ExitReason::SystemLimit,
                                incident,
                            );
                            break;
                        }
                    };
                }
                #[cfg(feature = "beam")]
                Signal::InternalSystemTask { .. } => {
                    unreachable!(
                        "selected native drains preclassify internal tasks under Service authority"
                    )
                }

                Signal::ResetSeqTrace { mut reply } => {
                    self.with_resident_mut(pid, |process| process.retire_stale_seq_trace_state());
                    reply.mark_process_liveness_alive();
                    if let Err(incident) = self.with_resident_owner(|owner| {
                        dreamvm_process::commit_prepared_resident_signal_delivery(owner, reply)
                    }) {
                        self.exit_process_with_contained_incident(
                            &resident_pid,
                            ExitReason::SystemLimit,
                            incident,
                        );
                        break;
                    }
                }

                Signal::NativeInfoRequest { mut reply } => {
                    let snapshot = self
                        .with_resident(
                            &resident_pid,
                            dreamvm_process::NativeResidentSnapshot::capture,
                        )
                        .flatten();
                    reply.select_native_info_snapshot(snapshot);
                    if let Err(incident) = self.with_resident_owner(|owner| {
                        dreamvm_process::commit_prepared_resident_signal_delivery(owner, reply)
                    }) {
                        self.exit_process_with_contained_incident(
                            &resident_pid,
                            ExitReason::SystemLimit,
                            incident,
                        );
                        break;
                    }
                }

                Signal::SetGroupLeader { new_leader } => {
                    self.with_resident_mut(pid, |process| {
                        process.group_leader = Some(new_leader);
                        process.add_signal_count_units(signal_outer_count_units);
                    });
                }

                Signal::GroupLeaderRequest {
                    new_leader,
                    mut reply,
                } => {
                    let changed = self
                        .with_rescheduled_resident_mut(pid, |process| {
                            if matches!(
                                process.status,
                                ProcessStatus::Exiting(_) | ProcessStatus::Exited
                            ) {
                                return false;
                            }
                            process.group_leader = Some(new_leader);
                            true
                        })
                        .unwrap_or(false);
                    self.with_resident_mut(pid, |process| {
                        process.add_signal_count_units(signal_outer_count_units);
                    });
                    if changed {
                        reply.select_suspension_tag_status(erly_symbols::Atom::known("true"));
                    }
                    if let Err(incident) = self.with_resident_owner(|owner| {
                        dreamvm_process::commit_prepared_resident_signal_delivery(owner, reply)
                    }) {
                        self.exit_process_with_contained_incident(
                            &resident_pid,
                            ExitReason::SystemLimit,
                            incident,
                        );
                        break;
                    }
                }

                Signal::ProcessFlagRequest {
                    save_calls,
                    mut reply,
                } => {
                    let mut signal_units = signal_outer_count_units;
                    if let Some(depth) = save_calls {
                        let previous = self
                            .with_rescheduled_resident_mut(pid, |process| {
                                if matches!(
                                    process.status,
                                    ProcessStatus::Exiting(_) | ProcessStatus::Exited
                                ) {
                                    return None;
                                }
                                let (prepared_depth, calls) = prepared_save_calls
                                    .expect("the exact front request reserves before removal");
                                assert_eq!(prepared_depth, depth);
                                let previous = process.flags.save_calls_depth.unwrap_or(0);
                                commit_save_calls_history(process, depth, calls);
                                Some(previous)
                            })
                            .flatten();
                        if let Some(previous) = previous {
                            reply.select_process_flag_previous(previous);
                            // process_flag_aux reports one reduction for the
                            // save-calls operation, in addition to the outer
                            // signal arm unit.
                            signal_units += 4;
                        }
                    }
                    self.with_resident_mut(pid, |process| {
                        process.add_signal_count_units(signal_units);
                    });
                    if let Err(incident) = self.with_resident_owner(|owner| {
                        dreamvm_process::commit_prepared_resident_signal_delivery(owner, reply)
                    }) {
                        self.exit_process_with_contained_incident(
                            &resident_pid,
                            ExitReason::SystemLimit,
                            incident,
                        );
                        break;
                    }
                }

                Signal::ProcessBooleanQuery { query, mut reply } => {
                    let value = match query {
                        dreamvm_process::ProcessBooleanQuery::Alive => {
                            self.with_resident_mut(pid, |process| {
                                process.add_signal_count_units(signal_outer_count_units);
                            });
                            true
                        }
                        dreamvm_process::ProcessBooleanQuery::SystemProcess => self
                            .with_resident(pid, |process| process.flags.system_process)
                            .unwrap_or(false),
                    };
                    if value {
                        reply.mark_process_liveness_alive();
                    }
                    if let Err(incident) = self.with_resident_owner(|owner| {
                        dreamvm_process::commit_prepared_resident_signal_delivery(owner, reply)
                    }) {
                        self.exit_process_with_contained_incident(
                            &resident_pid,
                            ExitReason::SystemLimit,
                            incident,
                        );
                        break;
                    }
                }

                Signal::RecipientTimerArm {
                    deadline,
                    payload,
                    kind,
                    ack,
                } => {
                    #[cfg(not(feature = "beam"))]
                    {
                        let _ = (deadline, kind);
                        drop(ack);
                        if let Some(incident) = retire_selected_send_values(payload) {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                    }
                    #[cfg(feature = "beam")]
                    {
                        use dreamvm_resources::SelectedTimerArmResult;
                        let admitted = self
                            .with_rescheduled_resident_mut(pid, |process| {
                                if matches!(
                                    process.status,
                                    ProcessStatus::Exiting(_) | ProcessStatus::Exited
                                ) {
                                    return None;
                                }
                                Some(process.prepare_recipient_bif_timer())
                            })
                            .flatten();
                        if admitted.is_none() {
                            // Target retirement selects the original no-timer Ref.
                            drop(ack);
                            if let Some(incident) = retire_selected_send_values(payload) {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                            continue;
                        }
                        if admitted.as_ref().is_some_and(|result| result.is_err())
                            || self.state.reserve_selected_timer_insertion().is_err()
                        {
                            ack.complete(SelectedTimerArmResult::SystemLimit);
                            if let Some(incident) = retire_selected_send_values(payload) {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                            continue;
                        }
                        let retirement = admitted
                            .expect("live timer recipient")
                            .expect("admitted timer cohort");
                        let held = self
                            .with_resident(pid, |process| {
                                process.is_suspended() || process.has_suspension_timer_custody()
                            })
                            .unwrap_or(false);
                        let reference = self.state.reserve_selected_timer_ref();
                        let payload = match build_selected_timer_payload(
                            &self.state,
                            &reference,
                            payload,
                            kind,
                        ) {
                            Ok(payload) => payload,
                            Err(_) => {
                                ack.complete(SelectedTimerArmResult::SystemLimit);
                                continue;
                            }
                        };
                        if let Err((_reference, _destination, payload)) =
                            self.state.commit_selected_timer_message_with_recipient(
                                reference.clone(),
                                deadline,
                                dreamvm_timer::SelectedTimerDestination::Pid(pid.clone()),
                                payload,
                                kind,
                                (!held).then_some(retirement),
                            )
                        {
                            ack.complete(SelectedTimerArmResult::SystemLimit);
                            if let Some(incident) = retire_selected_send_values(payload) {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                            continue;
                        }
                        let entry = if held {
                            dreamvm_process::ResidentBifTimer::Paused(
                                self.state
                                    .timers_mut()
                                    .take_selected_for_pause(
                                        &reference,
                                        pid,
                                        dreamvm_timer::now_ms(),
                                    )
                                    .expect("the exact recipient owns its newly committed timer"),
                            )
                        } else {
                            dreamvm_process::ResidentBifTimer::Active {
                                wheel: self.state.timers_mut().retirement_receipt(),
                            }
                        };
                        self.with_rescheduled_resident_mut(pid, |process| {
                            process.commit_recipient_bif_timer(reference.clone(), entry)
                        })
                        .expect("the original timer recipient retains its admitted slot");
                        ack.complete(SelectedTimerArmResult::Armed(reference));
                    }
                }

                Signal::ProcessSuspensionRequest { .. } => {
                    unreachable!(
                        "the original suspension request remains in its signal-fold holder"
                    )
                }

                Signal::SuspendTargetGone { target } => {
                    self.with_resident_mut(pid, |process| {
                        process.retire_selected_suspend_origin(&target)
                    });
                }

                Signal::ProcessSuspensionReply {
                    target,
                    control,
                    fence,
                } => {
                    use dreamvm_process::signal_queue::ProcessSuspensionControl as Control;
                    use dreamvm_resources::ProcessSuspensionResult as Result;
                    let result = fence.result();
                    self.with_resident_mut(pid, |process| match (result, control) {
                        (Result::Badarg | Result::DeadUnlessSuspending, _) => {
                            process.retire_selected_suspend_origin(&target)
                        }
                        (Result::True, Control::Suspend { .. }) => {
                            process.activate_selected_suspend_origin(&target)
                        }
                        (Result::True, Control::Resume)
                        | (
                            Result::SystemLimit,
                            Control::Suspend {
                                increment: true, ..
                            },
                        ) => process.release_selected_suspend_origin(&target),
                        _ => {}
                    });
                    fence.complete();
                    #[cfg(feature = "beam")]
                    let _ = self.publish_pending_trap(pid);
                }

                Signal::NativeInfoReply { fence } => {
                    fence.complete();
                    #[cfg(feature = "beam")]
                    let _ = self.publish_pending_trap(pid);
                }

                Signal::ProcessLivenessReply { fence } => {
                    fence.complete();
                    #[cfg(feature = "beam")]
                    let _ = self.publish_pending_trap(pid);
                }

                Signal::IntrospectRequest { .. } => unreachable!(
                    "selected taskless introspection is admitted before taking its boxed signal"
                ),

                Signal::IntrospectReply { fence } => {
                    fence.complete();
                    #[cfg(feature = "beam")]
                    let _ = self.publish_pending_trap(pid);
                }

                Signal::ImplicitReceiveMarker { reference } => {
                    let words = reference
                        .ids()
                        .try_into()
                        .expect("an implicit receive retains its original VM-minted reference");
                    self.with_resident_mut(pid, |process| {
                        process.inbox.apply_required_recv_marker(words);
                        process.add_signal_count_units(signal_outer_count_units);
                    });
                }

                Signal::PrimitivePortConnectGrant { grant } => {
                    #[cfg(feature = "beam")]
                    if let Some(deliveries) = deliveries {
                        if let Err(incident) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                grant.serve(&resident_pid, deliveries);
                            }))
                        {
                            self.exit_process_with_contained_incident(
                                &resident_pid,
                                ExitReason::SystemLimit,
                                incident,
                            );
                            return true;
                        }
                    } else {
                        drop(grant);
                    }
                    #[cfg(not(feature = "beam"))]
                    drop(grant);
                }
                Signal::InetControlOwnerGrant { grant } => {
                    grant.commit(resident_pid.clone());
                }
                _ => {}
            }
        }
        // OTP handle_incoming publishes the message prelude on handler
        // return. A normalization-only fetch and data-only self inspection
        // leave middle controls and their ordered suffix unpromoted.
        #[cfg(feature = "beam")]
        if matches!(
            self.residents
                .resident_required_inbox_prefix(pid)
                .ok()
                .flatten(),
            Some(crate::resident_store::RequiredInboxPrefix::Draining {
                reason: crate::resident_store::RequiredInboxPrefixReason::PrivateSignals
                    | crate::resident_store::RequiredInboxPrefixReason::SelfSignalSnapshot
                    | crate::resident_store::RequiredInboxPrefixReason::SelfSignals
                    | crate::resident_store::RequiredInboxPrefixReason::ControlSignals,
                ..
            })
        ) {
            self.with_resident_mut(pid, |process| {
                process.inbox.promote_handled_receive_prefix()
            });
        }
        progressed
    }

    /// Apply one native host monitor under the selected relationship owner.
    /// A capacity refusal leaves the HostOp at the private FIFO cutoff.
    #[cfg(not(feature = "beam"))]
    fn commit_selected_native_host_monitor(
        &mut self,
        observer: &DreamPid,
        target: &HostMonitorTarget,
        reference: &DreamRef,
        missing_reason: erly_symbols::Atom,
    ) -> Result<(), ()> {
        use dreamvm_process::signal_queue::MonitorObject;

        let (resolved, registered_name, object) = match target {
            HostMonitorTarget::Pid(pid) => {
                (Some(pid.clone()), None, MonitorObject::Pid(pid.clone()))
            }
            HostMonitorTarget::Name(name) => {
                let name = AtomIndex::pack(name.clone(), 0, 0);
                let node = AtomIndex::pack(self.state.local_node(), 0, 0);
                let resolved = match self.state.whereis_name(&name) {
                    Some(RegName::Pid(pid)) => Some(pid),
                    _ => None,
                };
                (
                    resolved,
                    Some(name.clone()),
                    MonitorObject::Name { name, node },
                )
            }
        };
        if let Some(pid) = resolved
            && pid.local_parts(self.state.identity_domain()).is_some()
        {
            // OTP bif.c::erts_monitor skips the relationship when an internal
            // process monitors itself, while still returning the fresh ref.
            if &pid == observer {
                return Ok(());
            }
            if self.home_is_local(&pid) {
                if self.resident_is_alive_observed(&pid) {
                    let origin_ready = self
                        .with_resident_mut(observer, |process| {
                            process
                                .try_reserve_selected_process_monitor_origin()
                                .is_ok()
                        })
                        .unwrap_or(false);
                    if !origin_ready {
                        return Err(());
                    }
                    let target_ready = self
                        .with_resident_mut(&pid, |process| {
                            process
                                .try_reserve_selected_process_monitor_target(
                                    registered_name.is_some(),
                                )
                                .is_ok()
                        })
                        .unwrap_or(false);
                    if !target_ready {
                        return Err(());
                    }
                    let established = self.with_resident_owner(|owner| {
                        ResidentCallbackContext::monitor(
                            owner,
                            observer,
                            &pid,
                            reference.clone(),
                            registered_name.clone(),
                        )
                        .is_some()
                    });
                    if established {
                        return Ok(());
                    }
                }
            } else {
                let route = self.state.prepare_resident_delivery_route(&pid)?;
                if let Some(route) = route {
                    let delivery = route.prepare_process_monitor_with_name(
                        reference.clone(),
                        observer.clone(),
                        registered_name.clone(),
                    )?;
                    let origin_ready = self
                        .with_resident_mut(observer, |process| {
                            process
                                .try_reserve_selected_process_monitor_origin()
                                .is_ok()
                        })
                        .unwrap_or(false);
                    if !origin_ready {
                        drop(delivery);
                        return Err(());
                    }
                    let local_node = AtomIndex::pack(self.state.local_node(), 0, 0);
                    let committed = self.with_resident_mut(observer, |process| {
                        if let Some(name) = registered_name.clone() {
                            process.commit_selected_local_name_monitor_origin(
                                reference.clone(),
                                name,
                                local_node,
                                pid.clone(),
                            );
                        } else {
                            process.commit_selected_process_monitor_origin(
                                reference.clone(),
                                pid.clone(),
                            );
                        }
                    });
                    if committed.is_none() {
                        drop(delivery);
                        return Ok(());
                    }
                    let mut context = ResidentCallbackContext {
                        state: &mut self.state,
                        residents: ResidentAccess::Unleased(&mut self.residents),
                        current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                        pending_selected_timer_delivery: None,
                    };
                    match dreamvm_process::commit_prepared_resident_signal_delivery(
                        &mut context,
                        delivery,
                    ) {
                        Ok(true) => return Ok(()),
                        Ok(false) => {
                            self.with_resident_mut(observer, |process| {
                                process.take_selected_process_monitor_origin(reference)
                            });
                        }
                        Err(incident) => {
                            self.exit_process_with_contained_incident(
                                observer,
                                ExitReason::SystemLimit,
                                incident,
                            );
                            return Ok(());
                        }
                    }
                }
            }
        }
        match self.publish_selected_immediate_monitor_down(
            observer,
            reference,
            object,
            missing_reason,
        ) {
            SelectedInboundMonitorExitPublication::Retry => Err(()),
            SelectedInboundMonitorExitPublication::Settled {
                retirement_incident,
                incident,
            }
            | SelectedInboundMonitorExitPublication::Fatal {
                retirement_incident,
                incident,
            } => {
                if let Some(incident) = incident {
                    self.exit_process_with_contained_incident(
                        observer,
                        ExitReason::SystemLimit,
                        incident,
                    );
                } else if retirement_incident {
                    self.exit_process(observer, ExitReason::SystemLimit);
                }
                if !retirement_incident && self.resident_is_alive(observer) {
                    // A native HostOp has no BEAM turn whose next receive can
                    // fetch this immediate result. Complete its accepted local
                    // arrival through the existing native owner before ack.
                    match self.drain_native_selected_resident_staging(
                        observer,
                        ResidentStagedDrainIntent::Service,
                    ) {
                        ResidentStagedDrainOutcome::Fatal(fatal) => {
                            self.finish_resident_staged_fatal(observer, fatal);
                        }
                        ResidentStagedDrainOutcome::Drained { .. }
                        | ResidentStagedDrainOutcome::SignalBoundary { .. } => {
                            self.drain_native_process_signals(observer);
                        }
                        _ => {}
                    }
                }
                Ok(())
            }
        }
    }

    /// Remove the selected monitor's target half before its observer origin.
    #[cfg(not(feature = "beam"))]
    fn commit_selected_native_host_demonitor(
        &mut self,
        observer: &DreamPid,
        reference: &DreamRef,
    ) -> Result<bool, ()> {
        let target = self
            .with_resident(observer, |process| {
                process
                    .rare_opt()
                    .and_then(|rare| rare.monitors_out.get(reference))
                    .and_then(OutgoingMonitorTarget::process_pid)
                    .cloned()
            })
            .flatten();
        let cleanup_target = if let Some(target) = target {
            if self.home_is_local(&target) {
                Some(target)
            } else {
                if let Some(route) = self.state.prepare_resident_delivery_route(&target)? {
                    let delivery = route.prepare_process_demonitor(reference.clone())?;
                    let mut context = ResidentCallbackContext {
                        state: &mut self.state,
                        residents: ResidentAccess::Unleased(&mut self.residents),
                        current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                        pending_selected_timer_delivery: None,
                    };
                    if let Err(incident) = dreamvm_process::commit_prepared_resident_signal_delivery(
                        &mut context,
                        delivery,
                    ) {
                        self.exit_process_with_contained_incident(
                            observer,
                            ExitReason::SystemLimit,
                            incident,
                        );
                        return Ok(false);
                    }
                }
                None
            }
        } else {
            None
        };
        Ok(self.with_resident_owner(|owner| {
            ResidentCallbackContext::commit_selected_process_demonitor(
                owner,
                observer,
                cleanup_target.as_ref(),
                reference,
            )
        }))
    }

    /// Publish both halves of a native host link, or preserve the source for
    /// retry before either half becomes visible.
    #[cfg(not(feature = "beam"))]
    fn commit_selected_native_host_link(
        &mut self,
        observer: &DreamPid,
        target: &DreamPid,
    ) -> Result<SelectedNativeHostLinkOutcome, ()> {
        if observer == target {
            return Ok(SelectedNativeHostLinkOutcome::Linked);
        }
        if !self.resident_is_alive_observed(target) {
            return Ok(SelectedNativeHostLinkOutcome::Missing);
        }
        if self
            .with_resident(observer, |process| {
                process.selected_process_link_state(target).0
            })
            .unwrap_or(false)
        {
            return Ok(SelectedNativeHostLinkOutcome::Linked);
        }
        if self.home_is_local(target) {
            let origin_ready = self
                .with_resident_mut(observer, |process| {
                    process.try_reserve_selected_process_link().is_ok()
                })
                .unwrap_or(false);
            if !origin_ready {
                return Err(());
            }
            let target_ready = self
                .with_resident_mut(target, |process| {
                    process.try_reserve_selected_process_link().is_ok()
                })
                .unwrap_or(false);
            if !target_ready {
                return Err(());
            }
            return Ok(
                if self.with_resident_owner(|owner| {
                    ResidentCallbackContext::link(owner, observer, target)
                }) {
                    SelectedNativeHostLinkOutcome::Linked
                } else {
                    SelectedNativeHostLinkOutcome::Missing
                },
            );
        }
        let Some(route) = self.state.prepare_resident_delivery_route(target)? else {
            return Ok(SelectedNativeHostLinkOutcome::Missing);
        };
        let delivery = route.prepare_dist_link(observer.clone()).map_err(|_| ())?;
        let origin_ready = self
            .with_resident_mut(observer, |process| {
                process.try_reserve_selected_process_link().is_ok()
            })
            .unwrap_or(false);
        if !origin_ready {
            drop(delivery);
            return Err(());
        }
        self.with_resident_mut(observer, |process| {
            process.commit_selected_process_link(target.clone());
        });
        let published = {
            let mut context = ResidentCallbackContext {
                state: &mut self.state,
                residents: ResidentAccess::Unleased(&mut self.residents),
                current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                pending_selected_timer_delivery: None,
            };
            dreamvm_process::commit_prepared_resident_signal_delivery(&mut context, delivery)
        };
        match published {
            Ok(true) => Ok(SelectedNativeHostLinkOutcome::Linked),
            Ok(false) => {
                self.with_resident_mut(observer, |process| {
                    process.take_selected_process_link(target)
                });
                Ok(SelectedNativeHostLinkOutcome::Missing)
            }
            Err(incident) => {
                self.exit_process_with_contained_incident(
                    observer,
                    ExitReason::SystemLimit,
                    incident,
                );
                Ok(SelectedNativeHostLinkOutcome::Contained)
            }
        }
    }

    /// Complete a previously acknowledged deferred link whose target has
    /// disappeared. The selected fold applies the linked noproc exit only
    /// after this source half and its signal carrier are published together.
    #[cfg(not(feature = "beam"))]
    fn publish_selected_native_host_link_noproc(
        &mut self,
        observer: &DreamPid,
        target: &DreamPid,
    ) -> Result<SelectedNativeHostLinkOutcome, ()> {
        let Some(route) = self.state.prepare_resident_delivery_route(observer)? else {
            return Ok(SelectedNativeHostLinkOutcome::Missing);
        };
        let mut roots = Vec::new();
        roots.try_reserve_exact(1).map_err(|_| ())?;
        roots.push(OwnedTerm::portable_atom(erly_symbols::Atom::known(
            "noproc",
        )));
        let recipe = dreamvm_process::ResidentSignalPublicationRecipe::selected_local_exit(
            target.clone(),
            dreamvm_process::SelectedInboundDistExitReasonKind::Abnormal,
            roots,
            None,
            true,
        )
        .expect("a linked noproc exit retains exactly one owned reason");
        let delivery = match route.prepare_signal_recipe_recover(recipe) {
            Ok(delivery) => delivery,
            Err((route, recipe)) => {
                let incident = retire_selected_send_values((route, recipe));
                if let Some(incident) = incident {
                    self.exit_process_with_contained_incident(
                        observer,
                        ExitReason::SystemLimit,
                        incident,
                    );
                    return Ok(SelectedNativeHostLinkOutcome::Contained);
                }
                return Err(());
            }
        };
        let reserved = self
            .with_resident_mut(observer, |process| {
                process.try_reserve_selected_process_link().is_ok()
            })
            .unwrap_or(false);
        if !reserved {
            if let Some(incident) = retire_selected_send_values(delivery) {
                self.exit_process_with_contained_incident(
                    observer,
                    ExitReason::SystemLimit,
                    incident,
                );
                return Ok(SelectedNativeHostLinkOutcome::Contained);
            }
            return Err(());
        }
        self.with_resident_mut(observer, |process| {
            process.commit_selected_process_link(target.clone());
        });
        let published = {
            let mut context = ResidentCallbackContext {
                state: &mut self.state,
                residents: ResidentAccess::Unleased(&mut self.residents),
                current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                pending_selected_timer_delivery: None,
            };
            dreamvm_process::commit_prepared_resident_signal_delivery(&mut context, delivery)
        };
        match published {
            Ok(true) => Ok(SelectedNativeHostLinkOutcome::Linked),
            Ok(false) => {
                self.with_resident_mut(observer, |process| {
                    process.take_selected_process_link(target)
                });
                Ok(SelectedNativeHostLinkOutcome::Missing)
            }
            Err(incident) => {
                self.exit_process_with_contained_incident(
                    observer,
                    ExitReason::SystemLimit,
                    incident,
                );
                Ok(SelectedNativeHostLinkOutcome::Contained)
            }
        }
    }

    /// Settle a selected unlink locally or publish its correlated target
    /// signal before acknowledging the native host operation.
    #[cfg(not(feature = "beam"))]
    fn commit_selected_native_host_unlink(
        &mut self,
        observer: &DreamPid,
        target: &DreamPid,
    ) -> Result<SelectedNativeHostLinkOutcome, ()> {
        if observer == target {
            return Ok(SelectedNativeHostLinkOutcome::Linked);
        }
        let (linked, unlinking) = self
            .with_resident(observer, |process| {
                process.selected_process_link_state(target)
            })
            .unwrap_or((false, false));
        if !linked || unlinking {
            return Ok(SelectedNativeHostLinkOutcome::Linked);
        }
        if self.home_is_local(target) {
            self.with_resident_owner(|owner| {
                ResidentCallbackContext::unlink(owner, observer, target)
            });
            return Ok(SelectedNativeHostLinkOutcome::Linked);
        }
        let Some(route) = self.state.prepare_resident_delivery_route(target)? else {
            self.with_resident_mut(observer, |process| {
                process.take_selected_process_link(target)
            });
            return Ok(SelectedNativeHostLinkOutcome::Linked);
        };
        let reserved = self
            .with_resident_mut(observer, |process| {
                process.try_reserve_selected_process_unlink().is_ok()
            })
            .unwrap_or(false);
        if !reserved {
            drop(route);
            return Err(());
        }
        let Some(id) = self.with_resident(observer, dreamvm_process::Process::next_unlink_id)
        else {
            return Ok(SelectedNativeHostLinkOutcome::Missing);
        };
        let delivery = route
            .prepare_dist_unlink(observer.clone(), id)
            .map_err(|_| ())?;
        self.with_resident_mut(observer, |process| {
            process.commit_selected_process_unlink(target.clone(), id);
        });
        let published = {
            let mut context = ResidentCallbackContext {
                state: &mut self.state,
                residents: ResidentAccess::Unleased(&mut self.residents),
                current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                pending_selected_timer_delivery: None,
            };
            dreamvm_process::commit_prepared_resident_signal_delivery(&mut context, delivery)
        };
        match published {
            Ok(true) => Ok(SelectedNativeHostLinkOutcome::Linked),
            Ok(false) => {
                self.with_resident_mut(observer, |process| {
                    process.take_selected_process_link(target)
                });
                Ok(SelectedNativeHostLinkOutcome::Linked)
            }
            Err(incident) => {
                self.exit_process_with_contained_incident(
                    observer,
                    ExitReason::SystemLimit,
                    incident,
                );
                Ok(SelectedNativeHostLinkOutcome::Contained)
            }
        }
    }

    /// Release one dead suspender under the target's current exact generation.
    #[cfg(feature = "beam")]
    pub(crate) fn commit_selected_release_suspend(
        &mut self,
        target: &DreamPid,
        suspender: DreamPid,
    ) -> bool {
        let route = match self.state.pid_directory_handle().resolve_route(target) {
            Ok(route) => route,
            Err(_) => return false,
        };
        self.commit_routed_resident_action(
            dreamvm_process::PreparedResidentPostleaseReconcile::release_suspend(route, suspender),
        )
    }
}
