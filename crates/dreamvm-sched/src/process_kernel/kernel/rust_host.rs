//! Root Rust host admission, drive and heap collection.

use crate::process_kernel::*;

// Standalone Rust hosts retain their existing soft GC threshold. They have no
// BEAM continuation/native redzone contract; physical safety belongs to B5.
pub(super) const RUST_HOST_GC_RESERVED_WORDS: usize = 1;

fn request_rust_host_gc_if_pressured(
    process: &mut dreamvm_process::Process,
    heap: &dreamvm_gc::ProcessTermScope<'_>,
) {
    let observation = heap.observation();
    let received = process.inbox.received_fragment_words();
    let three_quarters = |words: usize| words - words.div_ceil(4);
    let young_pressure = observation.young_len.saturating_add(received)
        >= three_quarters(observation.young_limit).max(2048);
    // A fresh heap has no Old block. Its zero capacity is not pressure.
    let old_pressure =
        observation.old_limit != 0 && observation.old_len >= three_quarters(observation.old_limit);
    let old_binary_pressure = observation.bin_old_vheap != 0
        && observation.bin_old_vheap >= observation.bin_old_vheap_size;
    let mut occupied = observation
        .young_len
        .saturating_add(observation.old_len)
        .saturating_add(received);
    if process.flags.max_heap_size_include_shared_binaries {
        occupied = occupied
            .saturating_add(observation.bin_vheap)
            .saturating_add(observation.bin_old_vheap);
    }
    // This is a conservative collection hint. The collector still performs
    // its exact root-qualified mailbox exclusion and max-heap admission.
    let max_heap_pressure = process
        .flags
        .max_heap_size
        .is_some_and(|limit| occupied >= three_quarters(limit));
    if young_pressure
        || old_pressure
        || old_binary_pressure
        || observation.cold_allocation_pressure
        || heap.is_bin_vheap_full()
        || max_heap_pressure
    {
        process.request_gc(if observation.minor_escalates || old_pressure {
            dreamvm_process::GcRequest::Major
        } else {
            dreamvm_process::GcRequest::Minor
        });
    }
}

#[cfg(feature = "beam")]
enum RustHostSendTraceAdvance {
    Pending,
    ChannelCommitted,
    Cancelled,
}

impl ProcessKernel {
    #[cfg(feature = "beam")]
    pub(crate) fn split_rust_host_gc_owner_with_collection_scratch<'scope>(
        &'scope mut self,
        pid: &'scope DreamPid,
        directory: DirectoryGeneration,
        purpose: crate::host_attachment::RustHostEffectPurpose,
    ) -> Result<
        (
            &'scope mut ProcessState,
            &'scope mut ResidentStore,
            RustHostNativeOwnerAuthority<'scope>,
            &'scope mut dreamvm_gc::ProcessGcScratch,
        ),
        RustHostGcBlock,
    > {
        self.split_rust_host_gc_owner_with_workspaces_for_source(
            pid, directory, purpose, None, None,
        )
        .map(|(state, residents, native, _build, gc)| (state, residents, native, gc))
    }

    /// Split one exact Rust-host resident from its opaque execution owner.
    ///
    /// This is deliberately separate from taskless absence authority. The
    /// returned proof retains the exact active attachment entry and proves
    /// that no stackful fiber shares the process while the Store heap scope is
    /// live.
    #[cfg(feature = "beam")]
    pub(crate) fn split_rust_host_gc_owner<'scope>(
        &'scope mut self,
        pid: &'scope DreamPid,
        directory: DirectoryGeneration,
        purpose: crate::host_attachment::RustHostEffectPurpose,
    ) -> Result<
        (
            &'scope mut ProcessState,
            &'scope mut ResidentStore,
            RustHostNativeOwnerAuthority<'scope>,
        ),
        RustHostGcBlock,
    > {
        self.split_rust_host_gc_owner_for_source(pid, directory, purpose, None, None)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn split_rust_host_gc_owner_for_source<'scope>(
        &'scope mut self,
        pid: &'scope DreamPid,
        directory: DirectoryGeneration,
        purpose: crate::host_attachment::RustHostEffectPurpose,
        retained_send: Option<HostAttachmentKey>,
        owner_exit_prefix: Option<HostAttachmentKey>,
    ) -> Result<
        (
            &'scope mut ProcessState,
            &'scope mut ResidentStore,
            RustHostNativeOwnerAuthority<'scope>,
        ),
        RustHostGcBlock,
    > {
        self.split_rust_host_gc_owner_with_scratch_for_source(
            pid,
            directory,
            purpose,
            retained_send,
            owner_exit_prefix,
        )
        .map(|(state, residents, native, _scratch)| (state, residents, native))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn split_rust_host_gc_owner_with_scratch_for_source<'scope>(
        &'scope mut self,
        pid: &'scope DreamPid,
        directory: DirectoryGeneration,
        purpose: crate::host_attachment::RustHostEffectPurpose,
        retained_send: Option<HostAttachmentKey>,
        owner_exit_prefix: Option<HostAttachmentKey>,
    ) -> Result<
        (
            &'scope mut ProcessState,
            &'scope mut ResidentStore,
            RustHostNativeOwnerAuthority<'scope>,
            &'scope mut Option<dreamvm_gc::ProcessHeap>,
        ),
        RustHostGcBlock,
    > {
        self.split_rust_host_gc_owner_with_workspaces_for_source(
            pid,
            directory,
            purpose,
            retained_send,
            owner_exit_prefix,
        )
        .map(|(state, residents, native, build, _gc)| (state, residents, native, build))
    }

    #[cfg(feature = "beam")]
    pub(crate) fn split_rust_host_gc_owner_with_workspaces_for_source<'scope>(
        &'scope mut self,
        pid: &'scope DreamPid,
        directory: DirectoryGeneration,
        purpose: crate::host_attachment::RustHostEffectPurpose,
        retained_send: Option<HostAttachmentKey>,
        owner_exit_prefix: Option<HostAttachmentKey>,
    ) -> Result<
        (
            &'scope mut ProcessState,
            &'scope mut ResidentStore,
            RustHostNativeOwnerAuthority<'scope>,
            &'scope mut Option<dreamvm_gc::ProcessHeap>,
            &'scope mut dreamvm_gc::ProcessGcScratch,
        ),
        RustHostGcBlock,
    > {
        let Self {
            state,
            residents,
            shutdown_authority: _,
            services: _,
            atom_table: _,
            host_op_tx: _,
            host_op_rx: _,
            peeked_trusted_host_op: _,
            host_op_router: _,
            bounded_tx: _,
            bounded_rx: _,
            external_ingress_active: _,
            quiescence_wake: _,
            pending_quiescence_acks: _,
            pending_selected_timer_delivery: _,
            scratch_build_heap,
            gc_scratch,
            pending_selected_off_vm_call: _,
            pending_selected_off_vm_send: _,
            pending_selected_host_relationship: _,
            #[cfg(feature = "beam")]
                prepared_selected_native_timers: _,
            #[cfg(feature = "beam")]
                selected_native_timer_owners: _,
            pending_selected_off_vm_eval: _,
            pending_selected_receive_traces: _,
            query_tx: _,
            query_rx: _,
            query_router: _,
            spawn_child_tx: _,
            spawn_child_rx: _,
            host_attachments,
            file_device_service: _,
            fibers,
            #[cfg(all(test, feature = "beam"))]
            native_gc_owner_proof_checks,
            eval_pending: _,
            live_node: _,
            external_ingress_notify: _,
            scheduler_doorbell: _,
            reply_scope: _,
            resource_owner_registry: _,
            gc_accounting: _,
            vm_registries: _,
            persistent_term_table: _,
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
        if fibers.contains(pid) {
            return Err(RustHostGcBlock::NativeFiber);
        }
        let attachment = if let Some(key) = owner_exit_prefix {
            assert!(
                purpose == crate::host_attachment::RustHostEffectPurpose::Live
                    && retained_send.is_none(),
                "owner-exit prefix roots do not grant callback or retained-send authority"
            );
            host_attachments.exact_owner_exit_root_authority(pid, directory, key)
        } else {
            match purpose {
                crate::host_attachment::RustHostEffectPurpose::Live => match retained_send {
                    Some(key) => {
                        host_attachments.exact_retained_send_root_authority(pid, directory, key)
                    }
                    None => host_attachments.exact_active_root_authority(pid, directory),
                },
                crate::host_attachment::RustHostEffectPurpose::TerminalCallback => {
                    host_attachments.exact_callback_root_authority(pid, directory)
                }
            }
        }
        .ok_or(RustHostGcBlock::MissingAttachment)?;
        Ok((
            state,
            residents,
            RustHostNativeOwnerAuthority {
                attachment,
                fibers,
                pid,
            },
            scratch_build_heap,
            gc_scratch,
        ))
    }

    /// Build one retained Rust-host send under its exact keyed root scope.
    ///
    /// Destination preflight has already frozen liveness, alias reservation,
    /// and trace-provider generation. This pass is the sole place the native
    /// recipe builds in a private scratch heap, without changing sender roots.
    /// It either returns the common owned send transaction, or preserves the
    /// exact plan/source for retry.
    #[cfg(feature = "beam")]
    pub(crate) fn prepare_rust_host_selected_send_source(
        &mut self,
        pid: &DreamPid,
        directory: DirectoryGeneration,
        key: HostAttachmentKey,
        pending: crate::host_attachment::PendingSelectedRustHostSend,
    ) -> RustHostSendSourceSettlement {
        use crate::host_attachment::{
            PendingSelectedRustHostSend, PendingSelectedRustHostSendState,
        };
        use crate::root_inventory::{
            RootCountPlan, RootScope, RustHostResidentSendDetachOutcome, RustHostRootInventory,
        };
        use dreamvm_interp::SelectedSendFailure as Failure;

        let purpose = pending.purpose();
        let state = pending.into_state();
        let (preflight, source_state, vm_registries) = match state {
            PendingSelectedRustHostSendState::Build {
                preflight,
                owned,
                plan,
                retirement_incident,
            } => (
                preflight,
                EitherRustHostSource::Build {
                    owned,
                    plan,
                    retirement_incident,
                },
                None,
            ),
            PendingSelectedRustHostSendState::Owned {
                preflight,
                source,
                retirement_incident,
            } => (
                preflight,
                EitherRustHostSource::Owned {
                    source,
                    retirement_incident,
                },
                None,
            ),
            PendingSelectedRustHostSendState::Detaching {
                preflight,
                request,
                retirement_incident,
            } => (
                preflight,
                EitherRustHostSource::Detaching {
                    request,
                    retirement_incident,
                },
                self.vm_registries.clone(),
            ),
            PendingSelectedRustHostSendState::PaidStart {
                preflight,
                request,
                sources,
                retirement_incident,
            } => (
                preflight,
                EitherRustHostSource::PaidStart {
                    request,
                    sources,
                    retirement_incident,
                },
                self.vm_registries.clone(),
            ),
            PendingSelectedRustHostSendState::PaidProgress {
                preflight,
                request,
                sources,
                retirement_incident,
            } => (
                preflight,
                EitherRustHostSource::PaidProgress {
                    request,
                    sources,
                    retirement_incident,
                },
                self.vm_registries.clone(),
            ),
            PendingSelectedRustHostSendState::PaidFailed {
                preflight,
                request,
                sources,
                error,
                retirement_incident,
            } => (
                preflight,
                EitherRustHostSource::PaidFailed {
                    request,
                    sources,
                    error,
                    retirement_incident,
                },
                self.vm_registries.clone(),
            ),
            other => {
                let pending = PendingSelectedRustHostSend::from_state_for(purpose, other);
                let incident = pending.retire_with_incident();
                return RustHostSendSourceSettlement::Fatal {
                    failure: Failure::StaleRequest,
                    retirement_incident: incident.is_some(),
                    incident,
                };
            }
        };
        let installed_detach = source_state.detach_request();
        let ordinary_trace_count = preflight.ordinary_trace_count();
        let (state_owner, residents, native_owner, scratch) = match self
            .split_rust_host_gc_owner_with_scratch_for_source(
                pid,
                directory,
                purpose,
                Some(key),
                None,
            ) {
            Ok(parts) => parts,
            Err(_) => {
                if let Some(request) = installed_detach {
                    let session = self
                        .with_resident_mut(pid, |process| {
                            process.take_resident_send_source_detach(request).ok()
                        })
                        .flatten();
                    if let Some(session) = session
                        && let Some(incident) = retire_selected_send_values(session)
                    {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
                let pending = PendingSelectedRustHostSend::from_state_for(
                    purpose,
                    source_state.with_preflight(preflight),
                );
                let incident = pending.retire_with_incident();
                return RustHostSendSourceSettlement::Fatal {
                    failure: Failure::StaleRequest,
                    retirement_incident: incident.is_some(),
                    incident,
                };
            }
        };
        if native_owner.attachment_key() != key || native_owner.receive_trace_pending() {
            return RustHostSendSourceSettlement::Retry(
                PendingSelectedRustHostSend::from_state_for(
                    purpose,
                    source_state.with_preflight(preflight),
                ),
            );
        }
        let mut admitted = match purpose {
            crate::host_attachment::RustHostEffectPurpose::Live => residents
                .lease_pid(pid)
                .expect("an exact RustHost attachment retains its resident")
                .map(RustHostSendLease::Live),
            crate::host_attachment::RustHostEffectPurpose::TerminalCallback => {
                claim_deferred_selected_owner_exit(residents, pid)
                    .ok()
                    .flatten()
                    .map(RustHostSendLease::Callback)
            }
        };
        let Some(mut lease) = admitted.take() else {
            drop(admitted);
            if let Some(request) = installed_detach {
                let session = residents
                    .with_resident_mut(pid, |process| {
                        process.take_resident_send_source_detach(request).ok()
                    })
                    .ok()
                    .flatten()
                    .flatten();
                if let Some(session) = session
                    && let Some(incident) = retire_selected_send_values(session)
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
            }
            let pending = PendingSelectedRustHostSend::from_state_for(
                purpose,
                source_state.with_preflight(preflight),
            );
            let incident = pending.retire_with_incident();
            return RustHostSendSourceSettlement::Fatal {
                failure: Failure::StaleRequest,
                retirement_incident: incident.is_some(),
                incident,
            };
        };
        drop(admitted);
        if let EitherRustHostSource::Build {
            owned,
            plan,
            retirement_incident: prior,
        } = source_state
        {
            let admitted = lease.with_gc_scope(key, |_, _, _| ()).is_ok();
            lease.finish();
            if !admitted {
                let pending = PendingSelectedRustHostSend::from_state_for(
                    purpose,
                    PendingSelectedRustHostSendState::Build {
                        preflight,
                        owned,
                        plan,
                        retirement_incident: prior,
                    },
                );
                let incident = pending.retire_with_incident();
                return RustHostSendSourceSettlement::Fatal {
                    failure: Failure::StaleRequest,
                    retirement_incident: incident.is_some(),
                    incident,
                };
            }
            // No resident heap scope or RunLease survives arbitrary source or
            // scratch-record retirement in the source-free transaction.
            return match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_with_scratch(
                scratch,
                state_owner.term_domain_lease(),
                owned,
                plan,
                |atom: erly_symbols::Atom| state_owner.atom_table().intern(atom.as_str()),
            ) {
                Ok((source, incident)) => RustHostSendSourceSettlement::PhaseAdvanced(
                    PendingSelectedRustHostSend::from_state_for(
                        purpose,
                        PendingSelectedRustHostSendState::Owned {
                            preflight,
                            source,
                            retirement_incident: prior || incident,
                        },
                    ),
                ),
                Err(failure) => {
                    let incident_bit = prior || failure.retirement_incident;
                    let hard_atom_cap =
                        super::super::off_vm::owned_build_hard_atom_cap(&failure.preparation);
                    match failure.outcome {
                        dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry {
                            owned,
                            plan,
                        } => {
                            if hard_atom_cap {
                                if let Some(incident) = retire_selected_send_values((owned, plan)) {
                                    RustHostSendSourceSettlement::Fatal {
                                        failure: Failure::Publication,
                                        retirement_incident: true,
                                        incident: Some(incident),
                                    }
                                } else if incident_bit {
                                    RustHostSendSourceSettlement::Fatal {
                                        failure: Failure::Publication,
                                        retirement_incident: true,
                                        incident: None,
                                    }
                                } else {
                                    RustHostSendSourceSettlement::SystemLimit
                                }
                            } else {
                                RustHostSendSourceSettlement::Retry(
                                    PendingSelectedRustHostSend::from_state_for(
                                        purpose,
                                        PendingSelectedRustHostSendState::Build {
                                            preflight,
                                            owned,
                                            plan,
                                            retirement_incident: incident_bit,
                                        },
                                    ),
                                )
                            }
                        }
                        dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal {
                            retirement_incident,
                        } => RustHostSendSourceSettlement::Fatal {
                            failure: Failure::Publication,
                            retirement_incident: incident_bit || retirement_incident,
                            incident: None,
                        },
                    }
                }
            };
        }
        let term_lease = state_owner.term_domain_lease();
        let mut phase_advanced = false;
        let mut detach_progressed = false;
        let mut detach_retirement = None;
        let mut paid_source_retirement = None;
        let mut paid_session_retirement = None;
        let prepared = lease.with_gc_scope(key, |process, mut heap_scope, mut store| {
            let start = match source_state {
                EitherRustHostSource::PaidFailed {
                    request,
                    sources,
                    error,
                    retirement_incident,
                } => {
                    let preparation = process
                        .with_resident_send_source_detach_mut(request, |session| {
                            session.take_native_owned_preparation()
                        })
                        .expect("the native source retains its Process slot")
                        .expect("the failed native child remains installed");
                    let (roles, previous, cancellation) = preparation.into_retry();
                    assert!(
                        previous.is_none(),
                        "initial native preparation has no prior observation"
                    );
                    assert!(detach_retirement.is_none());
                    detach_retirement = Some(cancellation);
                    let sources = sources.restore(roles);
                    if crate::root_inventory::cohort_detach_allocation_failure(&error) {
                        phase_advanced = true;
                        return RustHostSourceBuildPass::Retry(
                            PendingSelectedRustHostSendState::PaidStart {
                                preflight,
                                request,
                                sources,
                                retirement_incident,
                            },
                        );
                    }
                    paid_source_retirement = Some(sources);
                    paid_session_retirement =
                        process.take_resident_send_source_detach(request).ok();
                    return RustHostSourceBuildPass::Fatal {
                        failure: Failure::Detach,
                        retirement_incident,
                        incident: None,
                    };
                }
                EitherRustHostSource::PaidProgress {
                    request,
                    mut sources,
                    retirement_incident,
                } => {
                    let term_context = dreamvm_process::ProcessTermContext::new(&mut heap_scope);
                    let step = process
                        .with_resident_send_source_detach_mut(request, |session| {
                            term_context.advance_selected_owned_send_preparation_with_budget(
                                term_lease,
                                session
                                    .native_owned_preparation_mut()
                                    .expect("the native paid child remains installed"),
                                crate::process_kernel::REQUEST_SERVICE_WORK,
                            )
                        })
                        .expect("the native source retains its Process slot");
                    let reductions = u64::try_from(step.work_performed).unwrap_or(u64::MAX);
                    process.reductions = process.reductions.saturating_add(reductions);
                    if let Some(vm) = &vm_registries {
                        vm.runtime_metrics.add_reductions(reductions);
                    }
                    match step.result {
                        Ok(dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Pending) => {
                            detach_progressed = step.work_performed != 0;
                            return RustHostSourceBuildPass::Retry(
                                PendingSelectedRustHostSendState::PaidProgress {
                                    preflight,
                                    request,
                                    sources,
                                    retirement_incident,
                                },
                            );
                        }
                        Err(error) => {
                            return RustHostSourceBuildPass::Retry(
                                PendingSelectedRustHostSendState::PaidFailed {
                                    preflight,
                                    request,
                                    sources,
                                    error,
                                    retirement_incident,
                                },
                            );
                        }
                        Ok(dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Ready) => {}
                    }
                    let finish = process
                        .with_resident_send_source_detach_mut(request, |session| {
                            term_context.finish_selected_owned_send_preparation(
                                term_lease,
                                session
                                    .native_owned_preparation_mut()
                                    .expect("the native paid child remains installed"),
                            )
                        })
                        .expect("the native source retains its Process slot");
                    let reductions = u64::try_from(finish.work_performed).unwrap_or(u64::MAX);
                    process.reductions = process.reductions.saturating_add(reductions);
                    if let Some(vm) = &vm_registries {
                        vm.runtime_metrics.add_reductions(reductions);
                    }
                    let (roles, observation) = match finish.result {
                        Ok(output) => output,
                        Err(error) => {
                            return RustHostSourceBuildPass::Retry(
                                PendingSelectedRustHostSendState::PaidFailed {
                                    preflight,
                                    request,
                                    sources,
                                    error,
                                    retirement_incident,
                                },
                            );
                        }
                    };
                    let preparation = process
                        .with_resident_send_source_detach_mut(request, |session| {
                            session.take_native_owned_preparation()
                        })
                        .expect("the native source retains its Process slot")
                        .expect("the completed native child remains installed");
                    assert!(detach_retirement.is_none());
                    detach_retirement = Some(preparation.into_cancellation());
                    sources.set_observation(observation);
                    return RustHostSourceBuildPass::Ready(
                        crate::task::PendingResidentSend::rust_host_prepared(
                            preflight,
                            sources.restore(roles),
                            retirement_incident,
                        ),
                    );
                }
                EitherRustHostSource::PaidStart {
                    request,
                    sources,
                    retirement_incident,
                } => {
                    let (mut roles, paid) = match sources.into_native_paid_roles() {
                        Ok(parts) => parts,
                        Err(sources) => {
                            return RustHostSourceBuildPass::Retry(
                                PendingSelectedRustHostSendState::PaidStart {
                                    preflight,
                                    request,
                                    sources,
                                    retirement_incident,
                                },
                            );
                        }
                    };
                    let mut purposes = Vec::new();
                    if purposes.try_reserve_exact(roles.len()).is_err() {
                        return RustHostSourceBuildPass::Retry(
                            PendingSelectedRustHostSendState::PaidStart {
                                preflight,
                                request,
                                sources: paid.restore(roles),
                                retirement_incident,
                            },
                        );
                    }
                    purposes.push(dreamvm_term::SelectedSendCopyRole::PayloadLitopt);
                    if paid.has_label() {
                        purposes.push(dreamvm_term::SelectedSendCopyRole::Ordinary);
                    }
                    let term_context = dreamvm_process::ProcessTermContext::new(&mut heap_scope);
                    match term_context
                        .start_selected_owned_send_preparation(term_lease, &mut roles, purposes)
                    {
                        Ok(preparation) => {
                            process
                                .with_resident_send_source_detach_mut(request, |session| {
                                    session.install_native_owned_preparation(preparation)
                                })
                                .expect("the native source retains its exact Process slot");
                            phase_advanced = true;
                            return RustHostSourceBuildPass::Retry(
                                PendingSelectedRustHostSendState::PaidProgress {
                                    preflight,
                                    request,
                                    sources: paid,
                                    retirement_incident,
                                },
                            );
                        }
                        Err(error) => {
                            let sources = paid.restore(roles);
                            if crate::root_inventory::cohort_detach_allocation_failure(&error) {
                                return RustHostSourceBuildPass::Retry(
                                    PendingSelectedRustHostSendState::PaidStart {
                                        preflight,
                                        request,
                                        sources,
                                        retirement_incident,
                                    },
                                );
                            }
                            paid_source_retirement = Some(sources);
                            paid_session_retirement =
                                process.take_resident_send_source_detach(request).ok();
                            return RustHostSourceBuildPass::Fatal {
                                failure: Failure::Detach,
                                retirement_incident,
                                incident: None,
                            };
                        }
                    }
                }
                EitherRustHostSource::Build { .. } => {
                    unreachable!("source-free builds finish before the resident heap loan")
                }
                EitherRustHostSource::Owned {
                    source,
                    retirement_incident,
                } => (source, retirement_incident),
                EitherRustHostSource::Detaching {
                    request,
                    retirement_incident,
                } => {
                    let term_context = dreamvm_process::ProcessTermContext::new(&mut heap_scope);
                    let root_plan = RootCountPlan::rust_host(process);
                    let authorities = RustHostResidentRootAuthorities {
                        state: state_owner.gc_root_authorities(),
                        store: store.reborrow(),
                    };
                    let scope =
                        RootScope::split_rust_host(process, authorities, native_owner.reborrow());
                    let inventory = RustHostRootInventory::new(scope, root_plan);
                    let step = inventory.advance_owned_send_source_detach(
                        &term_context,
                        term_lease,
                        request,
                        &mut detach_retirement,
                    );
                    // RustHost scheduling accounts actual detach units once,
                    // independently of the BEAM Task reduction counter.
                    let reductions = u64::try_from(step.work_performed).unwrap_or(u64::MAX);
                    process.reductions = process.reductions.saturating_add(reductions);
                    if let Some(vm) = &vm_registries {
                        vm.runtime_metrics.add_reductions(reductions);
                    }
                    return match step.result {
                        Ok(RustHostResidentSendDetachOutcome::Retry) => {
                            detach_progressed = step.work_performed != 0;
                            RustHostSourceBuildPass::Retry(
                                PendingSelectedRustHostSendState::Detaching {
                                    preflight,
                                    request,
                                    retirement_incident,
                                },
                            )
                        }
                        Ok(RustHostResidentSendDetachOutcome::Ready { sources }) => {
                            let mut preflight = preflight;
                            if matches!(
                                &preflight.destination,
                                crate::task::PendingResidentSendDestination::LocalPid { .. }
                                    | crate::task::PendingResidentSendDestination::LocalAlias { .. }
                            ) {
                                preflight.completion =
                                    crate::task::PendingResidentSendCompletion::RustHost(
                                        Some(request),
                                        None,
                                        None,
                                    );
                                phase_advanced = true;
                                return RustHostSourceBuildPass::Retry(
                                    PendingSelectedRustHostSendState::PaidStart {
                                        preflight,
                                        request,
                                        sources,
                                        retirement_incident,
                                    },
                                );
                            }
                            RustHostSourceBuildPass::Ready(
                                crate::task::PendingResidentSend::rust_host_prepared(
                                    preflight,
                                    sources,
                                    retirement_incident,
                                ),
                            )
                        }
                        Err(failure)
                            if failure.is_allocation_retry()
                                && process.resident_send_source_detach_installed(request) =>
                        {
                            RustHostSourceBuildPass::Retry(
                                PendingSelectedRustHostSendState::Detaching {
                                    preflight,
                                    request,
                                    retirement_incident,
                                },
                            )
                        }
                        Err(_) => {
                            paid_session_retirement =
                                process.take_resident_send_source_detach(request).ok();
                            RustHostSourceBuildPass::Fatal {
                                failure: Failure::Detach,
                                retirement_incident,
                                incident: None,
                            }
                        }
                    };
                }
            };

            let term_context = dreamvm_process::ProcessTermContext::new(&mut heap_scope);
            let root_plan = RootCountPlan::rust_host(process);
            let authorities = RustHostResidentRootAuthorities {
                state: state_owner.gc_root_authorities(),
                store: store.reborrow(),
            };
            let scope = RootScope::split_rust_host(process, authorities, native_owner.reborrow());
            let inventory = RustHostRootInventory::new(scope, root_plan);
            match inventory.start_owned_send_source_detach(
                &term_context,
                term_lease,
                start.0,
                ordinary_trace_count,
                matches!(
                    &preflight.destination,
                    crate::task::PendingResidentSendDestination::LocalPid { .. }
                        | crate::task::PendingResidentSendDestination::LocalAlias { .. }
                ),
                if preflight.seq_trace_receiver.is_some() {
                    dreamvm_process::ResidentSendSeqTraceEffect::AdvanceAndEmit
                } else {
                    dreamvm_process::ResidentSendSeqTraceEffect::SuppressBeforeDelivery
                },
            ) {
                Ok(request) => {
                    phase_advanced = true;
                    RustHostSourceBuildPass::Retry(PendingSelectedRustHostSendState::Detaching {
                        preflight,
                        request,
                        retirement_incident: start.1,
                    })
                }
                Err(failure) if failure.failure.is_allocation_retry() => {
                    RustHostSourceBuildPass::Retry(PendingSelectedRustHostSendState::Owned {
                        preflight,
                        source: failure.source,
                        retirement_incident: start.1,
                    })
                }
                Err(failure) => {
                    drop(failure.source);
                    RustHostSourceBuildPass::Fatal {
                        failure: Failure::Detach,
                        retirement_incident: start.1,
                        incident: None,
                    }
                }
            }
        });
        lease.finish();
        if let Some(session) = paid_session_retirement.take()
            && let Some(incident) = retire_selected_send_values(session)
        {
            return RustHostSendSourceSettlement::Fatal {
                failure: Failure::Detach,
                retirement_incident: true,
                incident: Some(incident),
            };
        }
        if let Some(source) = paid_source_retirement.take()
            && let Some(incident) = retire_selected_send_values(source)
        {
            return RustHostSendSourceSettlement::Fatal {
                failure: Failure::Detach,
                retirement_incident: true,
                incident: Some(incident),
            };
        }
        if let Some(cancellation) = detach_retirement.take()
            && let Err(incident) = cancellation.retire()
        {
            return RustHostSendSourceSettlement::Fatal {
                failure: Failure::Detach,
                retirement_incident: true,
                incident: Some(incident),
            };
        }
        match prepared {
            Ok(RustHostSourceBuildPass::Ready(pending)) => {
                RustHostSendSourceSettlement::Ready(pending)
            }
            Ok(RustHostSourceBuildPass::Retry(state)) => {
                if detach_progressed {
                    // Preserve the bounded detach slice, but prompt the next
                    // outer pass now. Zero-work storage refusal keeps backoff.
                    self.external_ingress_notify.notify_one();
                }
                let pending = PendingSelectedRustHostSend::from_state_for(purpose, state);
                if phase_advanced {
                    RustHostSendSourceSettlement::PhaseAdvanced(pending)
                } else {
                    RustHostSendSourceSettlement::Retry(pending)
                }
            }
            Ok(RustHostSourceBuildPass::Fatal {
                failure,
                retirement_incident,
                incident,
            }) => RustHostSendSourceSettlement::Fatal {
                failure,
                retirement_incident,
                incident,
            },
            Err(_) => {
                if let Some(request) = installed_detach {
                    let session = residents
                        .with_resident_mut(pid, |process| {
                            process.take_resident_send_source_detach(request).ok()
                        })
                        .ok()
                        .flatten()
                        .flatten();
                    if let Some(session) = session
                        && let Some(incident) = retire_selected_send_values(session)
                    {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
                RustHostSendSourceSettlement::Fatal {
                    failure: Failure::StaleRequest,
                    retirement_incident: false,
                    incident: None,
                }
            }
        }
    }

    /// Build a hosted-exit reason in the private scratch heap, preserving
    /// the exact source on recoverable pressure and leaving resident roots alone.
    #[cfg(feature = "beam")]
    fn prepare_rust_host_selected_exit_source(
        &mut self,
        pid: &DreamPid,
        directory: DirectoryGeneration,
        key: HostAttachmentKey,
        owned: Vec<OwnedTerm>,
        plan: dreamvm_term::PreparedTermBuildPlan,
        prior_retirement_incident: bool,
    ) -> RustHostExitSourceBuildPass {
        let (state_owner, residents, native_owner, scratch) = match self
            .split_rust_host_gc_owner_with_scratch_for_source(
                pid,
                directory,
                crate::host_attachment::RustHostEffectPurpose::Live,
                None,
                None,
            ) {
            Ok(parts) => parts,
            Err(_) => return RustHostExitSourceBuildPass::Fatal,
        };
        if native_owner.attachment_key() != key || native_owner.receive_trace_pending() {
            return RustHostExitSourceBuildPass::Retry {
                owned,
                plan,
                retirement_incident: prior_retirement_incident,
            };
        }
        let Some(mut lease) = residents
            .lease_pid(pid)
            .expect("an exact RustHost attachment retains its resident")
        else {
            return RustHostExitSourceBuildPass::Fatal;
        };
        let admitted = lease.with_rust_host_gc_scope(key, |_, _, _| ()).is_ok();
        lease.finish_parked();
        if !admitted {
            return RustHostExitSourceBuildPass::Fatal;
        }
        match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_with_scratch(
            scratch,
            state_owner.term_domain_lease(),
            owned,
            plan,
            |atom: erly_symbols::Atom| state_owner.atom_table().intern(atom.as_str()),
        ) {
            Ok((source, retirement_incident)) => RustHostExitSourceBuildPass::Ready {
                source,
                retirement_incident: prior_retirement_incident || retirement_incident,
            },
            Err(failure) => match failure.outcome {
                dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan } => {
                    RustHostExitSourceBuildPass::Retry {
                        owned,
                        plan,
                        retirement_incident: prior_retirement_incident
                            || failure.retirement_incident,
                    }
                }
                dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal { .. } => {
                    RustHostExitSourceBuildPass::Fatal
                }
            },
        }
    }

    /// Publish one selected mailbox payload into an active Rust host.
    ///
    /// A distribution inbox front has no resident Action. The exact active
    /// attachment and Store lease are therefore the execution and root
    /// authorities for this transaction. The regular Rust-host scanner sees
    /// the published message on a later pass, after every heap borrow ends.
    #[cfg(feature = "beam")]
    #[allow(
        clippy::too_many_arguments,
        reason = "the retained payload, token purpose, delivery provenance and publication options join one exact owner transaction"
    )]
    pub(crate) fn publish_selected_rust_host_mailbox_payload(
        &mut self,
        target: &DreamPid,
        payload: SelectedMailboxPayload,
        token: dreamvm_process::InboxMessageTokenPurpose,
        priority: bool,
        wake_target: bool,
        output_count: usize,
        from: Option<dreamvm_resources::SelectedMessageFrom>,
        monitor_down: Option<DreamRef>,
    ) -> Result<Option<ResidentMailboxPublicationOutcome>, ResidentMailboxPublicationFailure> {
        // The replacement body may already have acknowledged readiness while
        // its original ReleaseDrive request remains in the startup FIFO. A
        // retained off-VM call cuts off that FIFO, so waiting for the request
        // here would deadlock its own receiver admission. Advance only the
        // same already-released runtime gate, with the existing exact resident
        // and attachment qualification. The queued request remains idempotent.
        if let Some(generation) = self
            .state
            .pid_directory_handle()
            .directory_generation(target)
        {
            self.release_runtime_host_gate_for_effect(target, generation);
        }
        let receive_vm = self.vm_registries.clone();
        let Some((directory, key)) = self.host_attachments.active_identity(target) else {
            return Err(ResidentMailboxPublicationFailure::RustHostOwner);
        };
        let atom_table = Arc::clone(&self.atom_table);
        let (state, residents, native_owner) = self
            .split_rust_host_gc_owner(target, directory, RustHostEffectPurpose::Live)
            .map_err(|_| ResidentMailboxPublicationFailure::RustHostOwner)?;
        let Some(mut lease) = residents
            .lease_pid(target)
            .map_err(|_| ResidentMailboxPublicationFailure::Resident)?
        else {
            return Ok(None);
        };
        let term_lease = state.term_domain_lease();
        let state_roots = state.gc_root_authorities();
        let transaction =
            match lease.with_rust_host_gc_scope(key, |process, mut heap_scope, mut store_roots| {
                if process.has_selected_receive_trace_holder() {
                    return Err(ResidentMailboxPublicationFailure::TracePending);
                }
                let routes = if from.is_some() {
                    prepare_selected_receive_trace_routes(receive_vm.as_deref(), process)
                        .map_err(|_| ResidentMailboxPublicationFailure::OutputAllocation)?
                } else {
                    Vec::new()
                };
                let mut output = Vec::new();
                output
                    .try_reserve_exact(output_count)
                    .map_err(|_| ResidentMailboxPublicationFailure::OutputAllocation)?;
                output.resize(output_count, heap_scope.non_value());
                let mut output = output.into_boxed_slice();
                if priority && process.try_prepare_signal_count_units().is_err() {
                    return Err(ResidentMailboxPublicationFailure::RootInventory);
                }
                let data_mode = dreamvm_process::inbox::InboxMessageDataMode::from_off_heap(
                    process.effective_message_queue_data_off_heap(),
                );
                let mut reservation = match monitor_down {
                    Some(reference) => process
                        .inbox
                        .reserve_monitor_down_message_insertion_with_mode(
                            reference,
                            token,
                            priority,
                            output.len(),
                            data_mode,
                        ),
                    None => process.inbox.reserve_message_insertion_with_mode(
                        token,
                        priority,
                        output.len(),
                        data_mode,
                    ),
                }
                .map_err(|_| ResidentMailboxPublicationFailure::Reservation)?;
                let receive_trace = from.and_then(|from| {
                    (!routes.is_empty()).then(|| dreamvm_process::SelectedPendingReceiveTrace {
                        bookmark: reservation.selected_message_bookmark(),
                        from,
                        routes,
                        message_source: None,
                        batch_prepared: false,
                    })
                });
                #[cfg(feature = "test-observability")]
                if take_test_selected_rust_host_mailbox_prepublication_refusal() {
                    process
                        .inbox
                        .cancel_message_insertion(reservation)
                        .expect("the refused RustHost mailbox retains its reservation");
                    return Err(ResidentMailboxPublicationFailure::OutputAllocation);
                }

                let destination = process.pid.clone();
                let incoming_message_allocation = heap_scope.incoming_message_allocation(
                    !process.effective_message_queue_data_off_heap(),
                    0,
                );
                let plan = RootCountPlan::rust_host(process);
                let authorities = RustHostResidentRootAuthorities {
                    state: state_roots,
                    store: store_roots.reborrow(),
                };
                let scope =
                    RootScope::split_rust_host(process, authorities, native_owner.reborrow());
                let inventory = RustHostRootInventory::new(scope, plan);
                let installed = {
                    let mut observe_reference = |reference| {
                        reservation.observe_priority_marker_reference(reference);
                    };
                    let ref_events =
                        priority.then_some(&mut observe_reference as &mut dyn FnMut([u32; 3]));
                    install_selected_mailbox_payload(
                        &mut heap_scope,
                        term_lease,
                        incoming_message_allocation,
                        inventory,
                        &atom_table,
                        payload,
                        &mut output,
                        ref_events,
                    )
                };
                let installed = match installed {
                    Ok(installed) => installed,
                    Err(error) => {
                        process
                            .inbox
                            .cancel_message_insertion(reservation)
                            .expect("an exclusive RustHost destination retains its reservation");
                        return Err(error);
                    }
                };
                let marker_units = process.inbox.publish_reserved_messages_with_fragment_span(
                    reservation,
                    output,
                    installed.fragment_words,
                    installed.fragment_span,
                );
                process.add_signal_count_units(marker_units);
                let retirement_incident = installed.retirement_incident;
                if let Some(receive_trace) = receive_trace {
                    process.install_selected_receive_trace_holder(receive_trace);
                }
                let (wake, disposition) = ResidentCallbackContext::classify_delivery_wake(
                    ResidentExecutionKind::RustHost,
                    process,
                    wake_target,
                    None,
                    false,
                );
                Ok((
                    ResidentMailboxPublicationOutcome {
                        target: destination,
                        retirement_incident,
                    },
                    wake,
                    disposition,
                ))
            }) {
                Ok(transaction) => transaction,
                Err(crate::resident_store::ResidentRootAuthorityBlock::Execution(_)) => {
                    Err(ResidentMailboxPublicationFailure::UnsupportedExecution)
                }
                Err(crate::resident_store::ResidentRootAuthorityBlock::LiteralRelease) => {
                    Err(ResidentMailboxPublicationFailure::RootInventory)
                }
            };

        let (outcome, wake, disposition) = match transaction {
            Ok(transaction) => transaction,
            Err(failure) => {
                finish_selected_lease_disposition(lease, PeerDisposition::Restore)
                    .map_err(|_| ResidentMailboxPublicationFailure::Resident)?;
                return Err(failure);
            }
        };
        // A direct import has no arrival Action. Its trace holder must remain
        // discoverable even when the native host is already runnable and no
        // delivery wake is needed. Retain the pre-sized Service while the
        // exact destination lease still owns the committed mailbox root.
        if lease.process().has_selected_receive_trace_holder() {
            lease.retain_immediate_general_service();
        }
        finish_selected_lease_disposition(lease, disposition)
            .map_err(|_| ResidentMailboxPublicationFailure::Resident)?;
        if wake == ResidentDeliveryWake::Owner {
            // Direct host-mailbox import must hand the committed message to
            // the restored owner's ordinary receive service.
            self.nominate_pending_resident_service(&outcome.target, 0, dreamvm_timer::now_ms())
                .expect("a published host mailbox retains its pre-reserved owner Service seat");
        }
        Ok(Some(outcome))
    }

    fn finish_selected_rust_host_fatal(
        &mut self,
        pid: &DreamPid,
        fatal: dreamvm_rust_process::RustHostFatalExit,
    ) {
        let selected = match fatal {
            dreamvm_rust_process::RustHostFatalExit::Closed => self
                .select_owned_replacement_host_exit(
                    pid,
                    OwnedTerm::portable_atom(erly_symbols::Atom::known("closed")),
                ),
            dreamvm_rust_process::RustHostFatalExit::RustPanic(message) => {
                self.select_live_panicked_host_exit(pid, message)
            }
        }
        .expect("a selected Rust-host fatal retains exact terminal authority");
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

    #[cfg(not(feature = "beam"))]
    pub(crate) fn accept_selected_native_host_send(
        &mut self,
        from: DreamPid,
        generation: Option<DirectoryGeneration>,
        dest: SendDest,
        source: SelectedHostSendSource,
    ) {
        self.accept_selected_native_host_send_for(
            from,
            generation,
            dest,
            source,
            RustHostEffectPurpose::Live,
        );
    }

    #[cfg(not(feature = "beam"))]
    fn accept_selected_native_host_send_for(
        &mut self,
        from: DreamPid,
        generation: Option<DirectoryGeneration>,
        dest: SendDest,
        source: SelectedHostSendSource,
        purpose: RustHostEffectPurpose,
    ) {
        let valid_subject = from.local_parts(self.state().identity_domain()).is_some()
            && match purpose {
                RustHostEffectPurpose::Live => generation.is_none_or(|generation| {
                    self.state()
                        .pid_directory_handle()
                        .directory_generation(&from)
                        == Some(generation)
                        && self.contains_resident(&from)
                        && self
                            .host_attachments
                            .selected_native_effect_identity(&from)
                            .map(|(active, _)| active)
                            == Some(generation)
                }),
                RustHostEffectPurpose::TerminalCallback => generation.is_some_and(|generation| {
                    self.hosted_callback_close_matches(&from, generation)
                }),
            };
        if !valid_subject || self.selected_host_op_cutoff_active() {
            if let Some(incident) = source.retire_with_incident() {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return;
        }
        if purpose == RustHostEffectPurpose::Live && !self.service_rust_host_cancellation(&from) {
            let op = match generation {
                Some(generation) => HostOp::Resident {
                    subject: from,
                    generation,
                    op: Box::new(dreamvm_node_substrate::ResidentHostOp::SendSource {
                        dest,
                        source,
                    }),
                },
                None => HostOp::OffVmSendSource { from, dest, source },
            };
            self.pending_selected_host_relationship =
                Some(PendingSelectedHostRelationship::from_operation(Some(op)));
            return;
        }
        let dest = match dest {
            SendDest::LocalName(name) => {
                let Some(RegName::Pid(target)) =
                    self.state().whereis_name(&AtomIndex::pack(name, 0, 0))
                else {
                    if let Some(incident) = source.retire_with_incident() {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    return;
                };
                SendDest::LocalPid(target)
            }
            other => other,
        };
        self.pending_selected_off_vm_send = Some(PendingSelectedOffVmSend {
            from,
            purpose: PendingSelectedHostPublicationPurpose::NativeSend {
                generation,
                dest,
                purpose,
            },
            state: PendingSelectedOffVmSendState::Semantic(source),
        });
    }

    /// Check the terminal callback against its sole parked owner-exit authority.
    pub(crate) fn hosted_callback_close_matches(
        &mut self,
        owner: &DreamPid,
        generation: DirectoryGeneration,
    ) -> bool {
        let Ok(Some(claim)) = claim_deferred_selected_owner_exit(&mut self.residents, owner) else {
            return false;
        };
        let prepared = claim
            .prepared
            .as_ref()
            .expect("a callback claim retains its close");
        let PreparedTerminalAttachment::RustHost(host) = &prepared.prepared.attachment else {
            return false;
        };
        self.host_attachments
            .terminal_callback_matches(host, owner, generation)
    }

    /// Consume one timer cancellation beside the exact deferred close.
    pub(crate) fn cancel_hosted_callback_timer(
        &mut self,
        owner: DreamPid,
        generation: DirectoryGeneration,
        timer_ref: DreamRef,
    ) {
        if !self.hosted_callback_close_matches(&owner, generation) {
            return;
        }
        self.access_selected_native_timer_admitted(owner, generation, timer_ref, true, None);
    }

    /// Publish one native-only host value through the selected resident owner.
    /// The immutable owned value remains at the FIFO cutoff until every
    /// destination allocation gate has passed; a retry never re-encodes it.
    #[cfg(not(feature = "beam"))]
    pub(crate) fn settle_selected_native_host_send(
        &mut self,
        from: DreamPid,
        generation: Option<DirectoryGeneration>,
        dest: SendDest,
        message: OwnedTerm,
        purpose: RustHostEffectPurpose,
    ) -> bool {
        let valid = match purpose {
            RustHostEffectPurpose::Live => generation.is_none_or(|generation| {
                self.state()
                    .pid_directory_handle()
                    .directory_generation(&from)
                    == Some(generation)
                    && self.contains_resident(&from)
                    && self
                        .host_attachments
                        .selected_native_effect_identity(&from)
                        .map(|(active, _)| active)
                        == Some(generation)
            }),
            RustHostEffectPurpose::TerminalCallback => generation
                .is_some_and(|generation| self.hosted_callback_close_matches(&from, generation)),
        };
        if !valid {
            if let Some(incident) = retire_selected_send_values(message) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return true;
        }
        // Registry cleanup transfers monitored callers into the parked close.
        // A protected terminal reply consumes that same sender before DOWN.
        if purpose == RustHostEffectPurpose::TerminalCallback
            && let Some(generation) = generation
            && let SendDest::LocalAliasRef { alias_ref } | SendDest::AliasRef { alias_ref } = &dest
            && alias_ref
                .local_parts(self.state().identity_domain())
                .is_some()
        {
            let directory = self.state().pid_directory_handle();
            let completion = claim_deferred_selected_owner_exit(&mut self.residents, &from)
                .ok()
                .flatten()
                .and_then(|mut claim| {
                    let prepared = claim.prepared.as_mut().expect("callback retains its close");
                    if prepared.prepared.directory != generation
                        || !prepared
                            .prepared
                            .cleanup
                            .owner_exit()
                            .matches_resident_close(&directory, &from, generation)
                    {
                        return None;
                    }
                    prepared
                        .prepared
                        .cleanup
                        .owner_exit_mut()
                        .take_closed_caller_alias(alias_ref)
                });
            if let Some(completion) = completion {
                if let Err(incident) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        completion.send_owned(message);
                    }))
                {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return true;
            }
        }
        let target = match dest.clone() {
            SendDest::LocalPid(target) => Some((target, None)),
            SendDest::LocalAliasRef { alias_ref } | SendDest::AliasRef { alias_ref }
                if alias_ref
                    .local_parts(self.state().identity_domain())
                    .is_some() =>
            {
                if let Some(target) = self.state().resolve_alias(&alias_ref) {
                    Some((target, Some(alias_ref)))
                } else {
                    let reservation = match self.state().reserve_selected_channel_alias(&alias_ref)
                    {
                        Ok(Some(reservation)) => reservation,
                        Ok(None) => {
                            if let Some(incident) = retire_selected_send_values(message) {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                            return true;
                        }
                        Err(()) => {
                            self.retry_selected_native_host_send(
                                from, generation, dest, message, purpose,
                            );
                            return true;
                        }
                    };
                    match reservation.commit() {
                        Some(sender) => {
                            if let Err(incident) =
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    sender.send_owned(message)
                                }))
                            {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                        }
                        None => {
                            if let Some(incident) = retire_selected_send_values(message) {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                        }
                    }
                    return true;
                }
            }
            SendDest::LocalName(name) => self
                .state()
                .whereis_name(&AtomIndex::pack(name, 0, 0))
                .and_then(|target| match target {
                    RegName::Pid(pid) => Some((pid, None)),
                    RegName::Port(_) => None,
                }),
            _ => None,
        };
        let Some((target, alias)) = target else {
            if let Some(incident) = retire_selected_send_values(message) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return true;
        };
        let route = match self.state().prepare_resident_delivery_route(&target) {
            Ok(Some(route)) => route,
            Ok(None) => {
                if let Some(incident) = retire_selected_send_values(message) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return true;
            }
            Err(()) => {
                self.retry_selected_native_host_send(from, generation, dest, message, purpose);
                return true;
            }
        };
        let mut roles = Vec::new();
        if roles.try_reserve_exact(1).is_err() {
            self.retry_selected_native_host_send(from, generation, dest, message, purpose);
            return true;
        }
        let payload =
            dreamvm_process::ResidentOwnedSendPayload::from_owned_message(message.clone());
        let mut delivery = if let Some(alias) = alias {
            let recipe = payload.into_alias_signal_with_storage(
                alias,
                dreamvm_resources::SelectedMessageFrom::Process(from.clone()),
                false,
                roles,
            );
            match route.prepare_signal_recipe_recover(recipe) {
                Ok(delivery) => delivery,
                Err((route, recipe)) => {
                    if let Some(incident) = retire_selected_send_values((route, recipe)) {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    self.retry_selected_native_host_send(from, generation, dest, message, purpose);
                    return true;
                }
            }
        } else {
            let staged = payload.into_local_message_with_storage(
                false,
                dreamvm_resources::SelectedMessageFrom::Process(from.clone()),
                roles,
            );
            match route.prepare_user_message_recover(staged) {
                Ok(delivery) => delivery,
                Err((route, staged)) => {
                    if let Some(incident) = retire_selected_send_values((route, staged)) {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    self.retry_selected_native_host_send(from, generation, dest, message, purpose);
                    return true;
                }
            }
        };
        if delivery.prepare_owner_local_message_storage().is_err() {
            if let Some(incident) = retire_selected_send_values(delivery) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            self.retry_selected_native_host_send(from, generation, dest, message, purpose);
            return true;
        }
        if !self.begin_process_request_send_publication(&from) {
            if let Some(incident) = retire_selected_send_values((delivery, message)) {
                crate::host_attachment::retire_panic_contained(incident);
            }
            return true;
        }
        let publication = self.with_resident_owner(|owner| {
            dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
        });
        if let Err(incident) = publication {
            crate::host_attachment::retire_panic_contained(incident);
        }
        if let Some(incident) = retire_selected_send_values(message) {
            crate::host_attachment::retire_panic_contained(incident);
        }
        true
    }

    #[cfg(not(feature = "beam"))]
    fn retry_selected_native_host_send(
        &mut self,
        from: DreamPid,
        generation: Option<DirectoryGeneration>,
        dest: SendDest,
        message: OwnedTerm,
        purpose: RustHostEffectPurpose,
    ) {
        self.pending_selected_off_vm_send = Some(PendingSelectedOffVmSend {
            from,
            purpose: PendingSelectedHostPublicationPurpose::NativeSend {
                generation,
                dest,
                purpose,
            },
            state: PendingSelectedOffVmSendState::Owned(message),
        });
    }

    /// Admit one scheduler-owned root Rust host through a closed transaction.
    ///
    /// Process and attachment preparation remains private through every
    /// capacity failure. The consuming tail publishes the resident and installs
    /// its active execution attachment without yielding control. An optional
    /// root gen-server name is registered immediately afterward; a collision
    /// synchronously reaps the candidate before initialization, task start, or
    /// PID escape and returns the exact active owner captured under the shared
    /// registry lock.
    #[doc(hidden)]
    pub fn admit_root_rust_host<T: dreamvm_rust_process::RustProcess>(
        &mut self,
        process: T,
        config: RootRustHostConfig,
    ) -> Result<DreamPid, RootRustHostAdmissionError> {
        self.admit_root_rust_host_with(process, config, None, || {})
    }

    #[cfg(feature = "beam")]
    pub(crate) fn admit_root_rust_host_with_static_placement<
        T: dreamvm_rust_process::RustProcess,
    >(
        &mut self,
        process: T,
        config: RootRustHostConfig,
        placement_directory: &MigrationOverride,
    ) -> Result<DreamPid, RootRustHostAdmissionError> {
        self.admit_root_rust_host_with(process, config, Some(placement_directory), || {})
    }

    pub(crate) fn admit_root_rust_host_with<T, F>(
        &mut self,
        process: T,
        config: RootRustHostConfig,
        placement_directory: Option<&MigrationOverride>,
        before_publish: F,
    ) -> Result<DreamPid, RootRustHostAdmissionError>
    where
        T: dreamvm_rust_process::RustProcess,
        F: FnOnce(),
    {
        let RootRustHostConfig {
            opts,
            trap_exit,
            native_type,
            registration,
        } = config;
        let mut reserved = self
            .reserve_direct_process(opts)
            .map_err(|_| RootRustHostAdmissionError::ProcessLimit)?;
        let pid = reserved.pid().clone();
        let generation = reserved.directory_generation();
        let (host, tracker) =
            dreamvm_rust_process::prepare_reserved_rust_process(pid.clone(), process);
        reserved.prepare_native_child(tracker, trap_exit, native_type);
        let prepared = self
            .host_attachments
            .prepare_active(Box::new(host), generation)
            .map_err(|_| RootRustHostAdmissionError::AttachmentCapacity)?;
        let attachment_key = prepared.key();

        let (published, placement_published) = self
            .publish_reserved_native_process(
                reserved,
                ResidentExecution::Active(ActiveExecution::RustHost(attachment_key)),
                PreparedResidentAttachment::ActiveRustHost(prepared),
                placement_directory,
                before_publish,
            )
            .map_err(|_| RootRustHostAdmissionError::ProcessLimit)?;
        debug_assert_eq!(published, pid);

        if let Some(name) = registration
            && let Err(failure) = self.register_child_name(name, pid.clone())
        {
            let (reason, existing) = failure.into_parts();
            let placement = placement_published.then(|| {
                placement_directory.expect("a published static placement retains its directory")
            });
            self.reap_failed_hosted_service_start_with_placement(&pid, placement);
            return Err(RootRustHostAdmissionError::Name { reason, existing });
        }
        Ok(pid)
    }

    pub(crate) fn prepare_pending_rust_host(
        &mut self,
        host: Box<dyn dreamvm_rust_process::DriveRustProcess>,
        generation: dreamvm_process::DirectoryGeneration,
        gate: crate::spawn_child::ChildDriveGate,
    ) -> PreparedHostAttachment {
        self.host_attachments
            .prepare_pending(host, generation, gate)
    }

    pub(crate) fn rust_host_gate_matches(
        &self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        key: HostAttachmentKey,
        gate: &crate::spawn_child::ChildDriveGate,
    ) -> bool {
        self.host_attachments
            .pending_matches(pid, generation, key, gate)
    }

    pub(crate) fn activate_pending_rust_host(
        &mut self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        key: HostAttachmentKey,
        gate: &crate::spawn_child::ChildDriveGate,
    ) -> bool {
        if !self.rust_host_gate_matches(pid, generation, key, gate) {
            return false;
        }
        let directory = self.state.pid_directory_handle();
        let Some(mut lease) = self.residents.lease_pid(pid).ok().flatten() else {
            return false;
        };
        let activation = match directory.prepare_pending_spawn_activation(
            lease
                .process_mut()
                .generation_claim_mut()
                .expect("a pending resident owns its generation"),
            pid,
            generation,
        ) {
            Ok(activation) => activation,
            Err(_) => {
                lease.finish_parked();
                return false;
            }
        };
        #[cfg(test)]
        let kind = if take_pending_native_activation_mismatch() {
            #[cfg(feature = "beam")]
            {
                crate::spawn_child::ChildExecutionKind::BeamFiber
            }
            #[cfg(not(feature = "beam"))]
            {
                crate::spawn_child::ChildExecutionKind::NativeFiber
            }
        } else {
            crate::spawn_child::ChildExecutionKind::RustHost(key)
        };
        #[cfg(not(test))]
        let kind = crate::spawn_child::ChildExecutionKind::RustHost(key);
        if !lease.activate_pending_native_child(pid, generation, kind, gate) {
            drop(activation);
            lease.finish_parked();
            return false;
        }
        activation.publish();
        lease.finish_parked();
        self.host_attachments.mark_active_gated(pid, key, gate);
        self.residents
            .nominate_pending_service(pid, 0, dreamvm_timer::now_ms())
            .expect("an activated Rust host retains its preadmitted initial Service seat");
        true
    }

    pub(crate) fn release_rust_host_gate(
        &mut self,
        pid: &DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        key: HostAttachmentKey,
        gate: &crate::spawn_child::ChildDriveGate,
    ) -> bool {
        if self
            .state()
            .pid_directory_handle()
            .directory_generation(pid)
            != Some(generation)
        {
            return false;
        }
        self.host_attachments.release(pid, generation, key, gate)
    }

    pub(crate) fn rust_host_pids(&self) -> Vec<DreamPid> {
        self.host_attachments
            .pids()
            .filter_map(|pid| self.resident_pid(pid))
            .collect()
    }

    #[cfg(feature = "beam")]
    pub(crate) fn prepare_rust_host_selected_send_preflight_for(
        &mut self,
        pid: &DreamPid,
        target: crate::task::PendingResidentSendTarget,
        purpose: crate::host_attachment::RustHostEffectPurpose,
    ) -> RustHostResidentSendPreflightOutcome {
        use crate::task::{PendingResidentSendCompletion, PendingResidentSendPreflight};
        use dreamvm_interp::SelectedSendFailure as Failure;

        if !self.service_rust_host_cancellation(pid) {
            return RustHostResidentSendPreflightOutcome::Retry(target);
        }

        let Some(vm) = self.vm_registries.as_deref() else {
            return RustHostResidentSendPreflightOutcome::Fatal {
                target,
                failure: Failure::ProgramGeneration,
            };
        };
        let sender = match purpose {
            crate::host_attachment::RustHostEffectPurpose::Live => self
                .with_resident(pid, |process| {
                    (process.pid.clone(), process.flags.sensitive)
                }),
            crate::host_attachment::RustHostEffectPurpose::TerminalCallback => {
                claim_deferred_selected_owner_exit(&mut self.residents, pid)
                    .ok()
                    .flatten()
                    .map(|claim| {
                        let prepared = claim.prepared.as_ref().expect("callback retains its close");
                        let process = &claim
                            .lease
                            .as_ref()
                            .expect("callback retains its original resident")
                            .body()
                            .process;
                        (prepared.pid().clone(), process.flags.sensitive)
                    })
            }
        };
        let Some((sender, sensitive)) = sender else {
            return RustHostResidentSendPreflightOutcome::Fatal {
                target,
                failure: Failure::StaleRequest,
            };
        };
        let routes = match if sensitive {
            Ok(Vec::new())
        } else {
            dreamvm_bif_erlang::trace::snapshot_selected_message_routes(
                vm,
                &sender,
                dreamvm_trace::registry::SelectedMessageTraceClass::Send,
            )
        } {
            Ok(routes) => routes,
            Err(_) => return RustHostResidentSendPreflightOutcome::Retry(target),
        };
        let mut ordinary = Vec::new();
        if ordinary.try_reserve_exact(routes.len()).is_err() {
            return RustHostResidentSendPreflightOutcome::Retry(target);
        }
        // A parked close owns the channel sender after alias registry removal.
        // Retain only correlation here; the final commit takes the sole sender.
        let deferred_alias = if purpose
            == crate::host_attachment::RustHostEffectPurpose::TerminalCallback
        {
            if let crate::task::PendingResidentSendTarget::Alias(alias) = &target {
                claim_deferred_selected_owner_exit(&mut self.residents, pid)
                    .ok()
                    .flatten()
                    .and_then(|claim| {
                        let prepared = claim.prepared.as_ref().expect("callback retains its close");
                        prepared
                            .prepared
                            .cleanup
                            .owner_exit()
                            .has_closed_caller_alias(alias)
                            .then(|| (alias.clone(), prepared.prepared.directory))
                    })
            } else {
                None
            }
        } else {
            None
        };
        let prepared = match prepare_selected_send_destination_in(
            &mut self.state,
            &sender,
            target,
            dreamvm_interp::SelectedSendPolicy::default(),
        ) {
            Ok(prepared) => prepared,
            Err(target) => return RustHostResidentSendPreflightOutcome::Retry(target),
        };
        let destination = match deferred_alias {
            Some((alias, generation))
                if matches!(
                    &prepared.destination,
                    crate::task::PendingResidentSendDestination::Dead
                ) =>
            {
                crate::task::PendingResidentSendDestination::DeferredCallerAlias {
                    alias,
                    generation,
                }
            }
            _ => prepared.destination,
        };
        RustHostResidentSendPreflightOutcome::Ready(PendingResidentSendPreflight {
            completion: PendingResidentSendCompletion::RustHost(None, None, None),
            destination,
            trace_target: prepared.trace_target,
            seq_trace_receiver: prepared.seq_trace_receiver,
            operation: prepared.operation,
            routes,
            ordinary,
        })
    }

    /// Return the exact rootless identity of the retained HostOp FIFO head.
    #[cfg(feature = "beam")]
    pub(crate) fn selected_rust_host_send_identity(
        &self,
    ) -> Option<(
        DreamPid,
        dreamvm_process::DirectoryGeneration,
        HostAttachmentKey,
    )> {
        self.host_attachments.selected_send_identity()
    }

    /// Return the rootless identity of the hosted-exit source blocking later
    /// HostOps.
    pub(crate) fn selected_rust_host_exit_identity(
        &self,
    ) -> Option<(
        DreamPid,
        dreamvm_process::DirectoryGeneration,
        HostAttachmentKey,
    )> {
        self.host_attachments.selected_hosted_exit_identity()
    }

    /// Advance one callback-owned hosted-exit source through semantic build
    /// and owner-exit admission. The `Waiting` state remains as a rootless
    /// HostOp cutoff until owner-exit preparation parks the complete close.
    pub(crate) fn drive_rust_host_selected_exit(
        &mut self,
        expected_pid: &DreamPid,
        expected_directory: dreamvm_process::DirectoryGeneration,
        expected_key: HostAttachmentKey,
    ) -> RustHostSelectedExitDrive {
        use crate::host_attachment::{PendingSelectedHostedExit, PendingSelectedHostedExitState};

        let Some((pid, directory, key, pending)) =
            self.host_attachments.take_selected_hosted_exit()
        else {
            return RustHostSelectedExitDrive::Retired;
        };
        if pid != *expected_pid || directory != expected_directory || key != expected_key {
            drop(pending);
            return RustHostSelectedExitDrive::Retired;
        }

        let (state, ack) = pending.into_parts();
        if !matches!(state, PendingSelectedHostedExitState::Waiting { .. })
            && ack
                .as_ref()
                .is_some_and(dreamvm_node_substrate::SelectedHostedExitAck::is_closed)
        {
            drop(PendingSelectedHostedExit::from_parts(state, ack));
            return RustHostSelectedExitDrive::Retired;
        }
        let next = match state {
            PendingSelectedHostedExitState::Source(source) => match source {
                source @ (dreamvm_node_substrate::SelectedHostedExitSource::Etf(_)
                | dreamvm_node_substrate::SelectedHostedExitSource::Semantic(_)) => {
                    let is_semantic = matches!(
                        &source,
                        dreamvm_node_substrate::SelectedHostedExitSource::Semantic(_)
                    );
                    let mut source = match source {
                        dreamvm_node_substrate::SelectedHostedExitSource::Etf(source)
                        | dreamvm_node_substrate::SelectedHostedExitSource::Semantic(source) => {
                            source
                        }
                        dreamvm_node_substrate::SelectedHostedExitSource::Owned(_) => {
                            unreachable!("the owned hosted-exit source was split above")
                        }
                    };
                    match source.prepare_in(self.state().identity_domain()) {
                        dreamvm_node_substrate::SelectedHostSendPreparation::Owned { message } => {
                            PendingSelectedHostedExitState::Owned(message)
                        }
                        dreamvm_node_substrate::SelectedHostSendPreparation::Ready {
                            owned,
                            plan,
                            retirement_incident,
                        } => PendingSelectedHostedExitState::Build {
                            owned,
                            plan,
                            retirement_incident,
                        },
                        dreamvm_node_substrate::SelectedHostSendPreparation::Retry => {
                            PendingSelectedHostedExitState::Source(if is_semantic {
                                dreamvm_node_substrate::SelectedHostedExitSource::Semantic(source)
                            } else {
                                dreamvm_node_substrate::SelectedHostedExitSource::Etf(source)
                            })
                        }
                        dreamvm_node_substrate::SelectedHostSendPreparation::Fatal { incident } => {
                            if let Some(incident) = incident {
                                crate::host_attachment::retire_panic_contained(incident);
                            }
                            if let Some(ack) = &ack {
                                let _ = ack.complete(
                                    dreamvm_node_substrate::SelectedHostedExitBuildOutcome::Rejected,
                                );
                            }
                            return RustHostSelectedExitDrive::Retired;
                        }
                    }
                }
                dreamvm_node_substrate::SelectedHostedExitSource::Owned(source) => {
                    PendingSelectedHostedExitState::Owned(source)
                }
            },
            PendingSelectedHostedExitState::Build {
                owned,
                plan,
                retirement_incident,
            } => {
                #[cfg(feature = "beam")]
                match self.prepare_rust_host_selected_exit_source(
                    &pid,
                    directory,
                    key,
                    owned,
                    plan,
                    retirement_incident,
                ) {
                    RustHostExitSourceBuildPass::Ready {
                        source,
                        retirement_incident,
                    } => {
                        report_running_resident_stateless_build_retirement(
                            retirement_incident,
                            "hosted exit source",
                        );
                        PendingSelectedHostedExitState::Owned(source)
                    }
                    RustHostExitSourceBuildPass::Retry {
                        owned,
                        plan,
                        retirement_incident,
                    } => PendingSelectedHostedExitState::Build {
                        owned,
                        plan,
                        retirement_incident,
                    },
                    RustHostExitSourceBuildPass::Fatal => {
                        if let Some(ack) = &ack {
                            let _ = ack.complete(
                                dreamvm_node_substrate::SelectedHostedExitBuildOutcome::Rejected,
                            );
                        }
                        return RustHostSelectedExitDrive::Retired;
                    }
                }
                #[cfg(not(feature = "beam"))]
                match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_with_scratch(
                    &mut self.scratch_build_heap,
                    self.state.term_domain_lease(),
                    owned,
                    plan,
                    |atom: erly_symbols::Atom| self.atom_table.intern(atom.as_str()),
                )
                .map_err(|failure| failure.outcome)
                {
                    Ok((source, build_retirement_incident)) => {
                        if retirement_incident || build_retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::rust_host_exit",
                                "selected hosted-exit source retirement contained a panic"
                            );
                        }
                        PendingSelectedHostedExitState::Owned(source)
                    }
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry {
                        owned,
                        plan,
                    }) => PendingSelectedHostedExitState::Build {
                        owned,
                        plan,
                        retirement_incident,
                    },
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal {
                        retirement_incident: build_retirement_incident,
                    }) => {
                        if retirement_incident || build_retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::rust_host_exit",
                                "selected hosted-exit owner construction contained a panic"
                            );
                        }
                        if let Some(ack) = &ack {
                            let _ = ack.complete(
                                dreamvm_node_substrate::SelectedHostedExitBuildOutcome::Rejected,
                            );
                        }
                        return RustHostSelectedExitDrive::Retired;
                    }
                }
            }
            PendingSelectedHostedExitState::Owned(reason) => {
                let callback_reason = ack.as_ref().map(|_| reason.clone());
                let waiting = PendingSelectedHostedExit::from_parts(
                    PendingSelectedHostedExitState::Waiting { callback_reason },
                    ack.clone(),
                );
                if self
                    .host_attachments
                    .restore_selected_hosted_exit(&pid, directory, key, waiting)
                    .is_err()
                {
                    let _ = reason;
                    return RustHostSelectedExitDrive::Retired;
                }
                let selected = self.select_owned_replacement_host_exit(&pid, reason);
                return match selected {
                    Ok(ResidentTerminalStart::Missing) | Err(_) => {
                        if let Some(ack) = &ack {
                            let _ = ack.complete(
                                dreamvm_node_substrate::SelectedHostedExitBuildOutcome::Rejected,
                            );
                        }
                        self.host_attachments
                            .complete_selected_hosted_exit_preparation(&pid);
                        RustHostSelectedExitDrive::Retired
                    }
                    Ok(ResidentTerminalStart::Deferred) => {
                        // Deferred also includes preparation retry. The exact
                        // parked-close commit publishes readiness later.
                        RustHostSelectedExitDrive::Installed
                    }
                    Ok(ResidentTerminalStart::Ready(selected)) => {
                        if let Some(ack) = &ack {
                            let _ = ack.complete(
                                dreamvm_node_substrate::SelectedHostedExitBuildOutcome::Rejected,
                            );
                        }
                        self.finish_selected_resident_terminal(selected);
                        RustHostSelectedExitDrive::Installed
                    }
                    Ok(ResidentTerminalStart::Prepared(prepared)) => {
                        if let Some(ack) = &ack {
                            let _ = ack.complete(
                                dreamvm_node_substrate::SelectedHostedExitBuildOutcome::Rejected,
                            );
                        }
                        self.finish_prepared_selected_resident_terminal(prepared);
                        RustHostSelectedExitDrive::Installed
                    }
                };
            }
            waiting @ PendingSelectedHostedExitState::Waiting { .. } => waiting,
        };
        match self.host_attachments.restore_selected_hosted_exit(
            &pid,
            directory,
            key,
            PendingSelectedHostedExit::from_parts(next, ack),
        ) {
            Ok(()) => RustHostSelectedExitDrive::Retry,
            Err(pending) => {
                drop(pending);
                RustHostSelectedExitDrive::Retired
            }
        }
    }

    /// Advance one retained Rust-host send without borrowing a BEAM Task.
    ///
    /// The holder is withdrawn and restored internally. Every retry therefore
    /// keeps the HostOp cutoff active, while a fatal result has already retired
    /// the exact semantic or owned source. The caller owns only the later host
    /// terminal decision and the returned first containment incident.
    #[cfg(feature = "beam")]
    #[allow(
        clippy::result_large_err,
        reason = "normalization refusal retains the exact send holder for postlease retirement without allocating"
    )]
    pub(crate) fn drive_rust_host_selected_send(
        &mut self,
        mut port_table: Option<&mut dreamvm_port::PortTable>,
        expected_pid: &DreamPid,
        expected_directory: dreamvm_process::DirectoryGeneration,
        expected_key: HostAttachmentKey,
    ) -> RustHostSelectedSendDrive {
        use crate::host_attachment::{
            PendingSelectedRustHostSend, PendingSelectedRustHostSendState,
        };
        use dreamvm_interp::SelectedSendFailure as Failure;
        use dreamvm_messaging::SelectedNodeReplyPreparation;

        let Some((pid, directory, key, pending)) = self.host_attachments.take_selected_send()
        else {
            return RustHostSelectedSendDrive::Fatal {
                failure: Failure::StaleRequest,
                retirement_incident: false,
                incident: None,
            };
        };
        if pid != *expected_pid || directory != expected_directory || key != expected_key {
            return self.restore_rust_host_selected_send(pid, directory, key, pending);
        }

        let purpose = pending.purpose();
        let state = pending.into_state();
        let mut phase_advanced = false;
        let next = match state {
            PendingSelectedRustHostSendState::Unprepared { target, source } => {
                match self.prepare_rust_host_selected_send_preflight_for(&pid, target, purpose) {
                    RustHostResidentSendPreflightOutcome::Ready(preflight) => {
                        phase_advanced = true;
                        PendingSelectedRustHostSendState::Preflight { preflight, source }
                    }
                    RustHostResidentSendPreflightOutcome::Retry(target) => {
                        PendingSelectedRustHostSendState::Unprepared { target, source }
                    }
                    RustHostResidentSendPreflightOutcome::Fatal { target, failure } => {
                        let pending = PendingSelectedRustHostSend::from_state_for(
                            purpose,
                            PendingSelectedRustHostSendState::Unprepared { target, source },
                        );
                        return Self::fatal_rust_host_selected_send(pending, failure, false, None);
                    }
                }
            }
            PendingSelectedRustHostSendState::Preflight { preflight, source } => match source {
                crate::host_attachment::PendingSelectedRustHostSendSource::Reply(mut reply) => {
                    match reply.prepare_in(self.state().identity_domain()) {
                        SelectedNodeReplyPreparation::Ready {
                            recipe,
                            retirement_incident,
                        } => {
                            let (owned, plan) = recipe.into_parts();
                            phase_advanced = true;
                            PendingSelectedRustHostSendState::Build {
                                preflight,
                                owned,
                                plan,
                                retirement_incident,
                            }
                        }
                        SelectedNodeReplyPreparation::Retry(_) => {
                            PendingSelectedRustHostSendState::Preflight {
                                preflight,
                                source:
                                    crate::host_attachment::PendingSelectedRustHostSendSource::Reply(
                                        reply,
                                    ),
                            }
                        }
                        SelectedNodeReplyPreparation::Fatal {
                            rejection: _,
                            incident,
                        } => {
                            let pending = PendingSelectedRustHostSend::from_state_for(purpose,
                                PendingSelectedRustHostSendState::Preflight {
                                    preflight,
                                    source: crate::host_attachment::PendingSelectedRustHostSendSource::Reply(
                                        reply,
                                    ),
                                },
                            );
                            return Self::fatal_rust_host_selected_send(
                                pending,
                                Failure::Publication,
                                incident.is_some(),
                                incident,
                            );
                        }
                    }
                }
                crate::host_attachment::PendingSelectedRustHostSendSource::Host(mut host) => {
                    match host.prepare_in(self.state().identity_domain()) {
                        dreamvm_node_substrate::SelectedHostSendPreparation::Owned { message } => {
                            phase_advanced = true;
                            PendingSelectedRustHostSendState::Owned {
                                preflight,
                                source: message,
                                retirement_incident: false,
                            }
                        }
                        dreamvm_node_substrate::SelectedHostSendPreparation::Ready {
                            owned,
                            plan,
                            retirement_incident,
                        } => {
                            phase_advanced = true;
                            PendingSelectedRustHostSendState::Build {
                                preflight,
                                owned,
                                plan,
                                retirement_incident,
                            }
                        }
                        dreamvm_node_substrate::SelectedHostSendPreparation::Retry => {
                            PendingSelectedRustHostSendState::Preflight {
                                preflight,
                                source:
                                    crate::host_attachment::PendingSelectedRustHostSendSource::Host(
                                        host,
                                    ),
                            }
                        }
                        dreamvm_node_substrate::SelectedHostSendPreparation::Fatal { incident } => {
                            let pending = PendingSelectedRustHostSend::from_state_for(purpose,
                                PendingSelectedRustHostSendState::Preflight {
                                    preflight,
                                    source: crate::host_attachment::PendingSelectedRustHostSendSource::Host(
                                        host,
                                    ),
                                },
                            );
                            return Self::fatal_rust_host_selected_send(
                                pending,
                                Failure::Publication,
                                incident.is_some(),
                                incident,
                            );
                        }
                    }
                }
            },
            build @ (PendingSelectedRustHostSendState::Build { .. }
            | PendingSelectedRustHostSendState::Owned { .. }
            | PendingSelectedRustHostSendState::Detaching { .. }
            | PendingSelectedRustHostSendState::PaidStart { .. }
            | PendingSelectedRustHostSendState::PaidProgress { .. }
            | PendingSelectedRustHostSendState::PaidFailed { .. }) => {
                let pending = PendingSelectedRustHostSend::from_state_for(purpose, build);
                match self.prepare_rust_host_selected_send_source(&pid, directory, key, pending) {
                    RustHostSendSourceSettlement::SystemLimit => {
                        return RustHostSelectedSendDrive::SystemLimit;
                    }
                    RustHostSendSourceSettlement::Ready(pending) => {
                        phase_advanced = true;
                        PendingSelectedRustHostSendState::Prepared(pending)
                    }
                    RustHostSendSourceSettlement::PhaseAdvanced(pending) => {
                        // Installation owns the exact detach request before another
                        // bounded slice; publication and pending slices still wait.
                        return match self
                            .restore_rust_host_selected_send(pid, directory, key, pending)
                        {
                            RustHostSelectedSendDrive::Retry => {
                                RustHostSelectedSendDrive::PhaseAdvanced
                            }
                            outcome => outcome,
                        };
                    }
                    RustHostSendSourceSettlement::Retry(pending) => {
                        return self.restore_rust_host_selected_send(pid, directory, key, pending);
                    }
                    RustHostSendSourceSettlement::Fatal {
                        failure,
                        retirement_incident,
                        incident,
                    } => {
                        return RustHostSelectedSendDrive::Fatal {
                            failure,
                            retirement_incident,
                            incident,
                        };
                    }
                }
            }
            PendingSelectedRustHostSendState::Repricing {
                request,
                pending,
                phase,
            } => {
                return self.drive_rust_host_send_reprice(
                    pid, directory, key, purpose, request, pending, phase,
                );
            }
            PendingSelectedRustHostSendState::Prepared(pending) => {
                let detach_request = pending.rust_host_detach_request();
                if purpose == RustHostEffectPurpose::TerminalCallback
                    && !self.hosted_callback_close_matches(&pid, directory)
                {
                    let incident = detach_request.and_then(|request| {
                        self.retire_rust_host_send_session(&pid, purpose, request)
                    });
                    return Self::fatal_rust_host_selected_send(
                        PendingSelectedRustHostSend::from_state_for(
                            purpose,
                            PendingSelectedRustHostSendState::Prepared(pending),
                        ),
                        Failure::StaleRequest,
                        incident.is_some(),
                        incident,
                    );
                }

                let normalized = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    ActiveBeamKernelResidentScope::<'_>::prepare_rust_host_send_trace_sources(
                        &pid,
                        self.vm_registries.as_deref(),
                        pending,
                    )
                }))
                .unwrap_or_else(|incident| {
                    Err(RustHostResidentSendSettlement::Fatal {
                        failure: Failure::Publication,
                        retirement_incident: true,
                        incident: Some(incident),
                    })
                });
                let settlement = match normalized {
                    Err(settlement) => settlement,
                    Ok(mut pending) => {
                        match self.advance_rust_host_send_filters(
                            &pid,
                            directory,
                            key,
                            purpose,
                            &mut pending,
                        ) {
                            Ok(true) => {}
                            Ok(false) => {
                                return self.restore_rust_host_selected_send(
                                    pid,
                                    directory,
                                    key,
                                    PendingSelectedRustHostSend::from_state_for(
                                        purpose,
                                        PendingSelectedRustHostSendState::Prepared(pending),
                                    ),
                                );
                            }
                            Err(failure) => {
                                let incident = detach_request.and_then(|request| {
                                    self.retire_rust_host_send_session(&pid, purpose, request)
                                });
                                return Self::fatal_rust_host_selected_send(
                                    PendingSelectedRustHostSend::from_state_for(
                                        purpose,
                                        PendingSelectedRustHostSendState::Prepared(pending),
                                    ),
                                    failure,
                                    incident.is_some(),
                                    incident,
                                );
                            }
                        }
                        let mut request = self.host_attachments.take_request(&pid);
                        let mut context = ResidentCallbackContext {
                            state: &mut self.state,
                            residents: ResidentAccess::Unleased(&mut self.residents),
                            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                            pending_selected_timer_delivery: None,
                        };
                        let settlement =
                            ActiveBeamKernelResidentScope::<'_>::settle_rust_host_selected_send_in(
                                &mut context,
                                port_table.as_deref_mut(),
                                self.vm_registries.as_deref(),
                                &pid,
                                purpose,
                                pending,
                                request.as_mut().map(|request| &mut request[0]),
                            );
                        if let Some(request) = request
                            && let Err(request) =
                                self.host_attachments.restore_request(&pid, request)
                        {
                            drop(request);
                        }
                        settlement
                    }
                };
                match settlement {
                    RustHostResidentSendSettlement::Installed => {
                        return RustHostSelectedSendDrive::Installed;
                    }
                    RustHostResidentSendSettlement::Reprice(pending) => {
                        let request = pending
                            .rust_host_detach_request()
                            .expect("native repricing retains its Process request");
                        return self.restore_rust_host_selected_send(
                            pid,
                            directory,
                            key,
                            PendingSelectedRustHostSend::from_state_for(
                                purpose,
                                PendingSelectedRustHostSendState::Repricing {
                                    request,
                                    pending,
                                    phase: crate::host_attachment::RustHostSendRepricePhase::Start,
                                },
                            ),
                        );
                    }
                    RustHostResidentSendSettlement::Cancelled(pending) => {
                        if let Some(request) = detach_request
                            && let Some(incident) =
                                self.retire_rust_host_send_session(&pid, purpose, request)
                        {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        if let Some(incident) = pending.retire_with_incident() {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        return RustHostSelectedSendDrive::Installed;
                    }
                    RustHostResidentSendSettlement::Retry(mut pending) => {
                        let channel_committed = match self.advance_rust_host_send_trace_event(
                            &pid,
                            port_table,
                            &mut pending,
                        ) {
                            Ok(RustHostSendTraceAdvance::Pending) => false,
                            Ok(RustHostSendTraceAdvance::ChannelCommitted) => true,
                            Ok(RustHostSendTraceAdvance::Cancelled) => {
                                if let Some(request) = detach_request
                                    && let Some(incident) =
                                        self.retire_rust_host_send_session(&pid, purpose, request)
                                {
                                    crate::host_attachment::retire_panic_contained(incident);
                                }
                                if let Some(incident) = pending.retire_with_incident() {
                                    crate::host_attachment::retire_panic_contained(incident);
                                }
                                return RustHostSelectedSendDrive::Installed;
                            }
                            Err(mut incident) => {
                                if let Some(request) = detach_request
                                    && let Some(later) =
                                        self.retire_rust_host_send_session(&pid, purpose, request)
                                {
                                    retain_first_panic(Err(later), &mut incident);
                                }
                                return Self::fatal_rust_host_selected_send(
                                    PendingSelectedRustHostSend::from_state_for(
                                        purpose,
                                        PendingSelectedRustHostSendState::Prepared(pending),
                                    ),
                                    Failure::Publication,
                                    incident.is_some(),
                                    incident,
                                );
                            }
                        };
                        let restored = self.restore_rust_host_selected_send(
                            pid,
                            directory,
                            key,
                            PendingSelectedRustHostSend::from_state_for(
                                purpose,
                                PendingSelectedRustHostSendState::Prepared(pending),
                            ),
                        );
                        return match restored {
                            RustHostSelectedSendDrive::Retry if channel_committed => {
                                RustHostSelectedSendDrive::PhaseAdvanced
                            }
                            outcome => outcome,
                        };
                    }
                    RustHostResidentSendSettlement::FatalRetiring {
                        mut retirement_incident,
                        pending,
                        failure,
                        mut incident,
                    } => {
                        if let Some(request) = detach_request
                            && let Some(later) =
                                self.retire_rust_host_send_session(&pid, purpose, request)
                        {
                            retirement_incident = true;
                            retain_first_panic(Err(later), &mut incident);
                        }
                        return Self::fatal_rust_host_selected_send(
                            PendingSelectedRustHostSend::from_state_for(
                                purpose,
                                PendingSelectedRustHostSendState::Prepared(pending),
                            ),
                            failure,
                            retirement_incident || incident.is_some(),
                            incident,
                        );
                    }
                    RustHostResidentSendSettlement::Fatal {
                        failure,
                        mut retirement_incident,
                        mut incident,
                    } => {
                        if let Some(request) = detach_request
                            && let Some(later) =
                                self.retire_rust_host_send_session(&pid, purpose, request)
                        {
                            retirement_incident = true;
                            retain_first_panic(Err(later), &mut incident);
                        }
                        return RustHostSelectedSendDrive::Fatal {
                            failure,
                            retirement_incident,
                            incident,
                        };
                    }
                }
            }
        };
        let restored = self.restore_rust_host_selected_send(
            pid,
            directory,
            key,
            PendingSelectedRustHostSend::from_state_for(purpose, next),
        );
        match restored {
            RustHostSelectedSendDrive::Retry if phase_advanced => {
                RustHostSelectedSendDrive::PhaseAdvanced
            }
            outcome => outcome,
        }
    }

    /// The host FIFO holder is withdrawn here, with no resident or registry loan.
    /// Preserve whether the original source advanced, published its channel
    /// reply, or was cancelled before any send prefix became observable.
    #[cfg(feature = "beam")]
    fn advance_rust_host_send_trace_event(
        &mut self,
        sender: &DreamPid,
        port_table: Option<&mut dreamvm_port::PortTable>,
        pending: &mut crate::task::PendingResidentSend,
    ) -> Result<RustHostSendTraceAdvance, Option<crate::host_attachment::HostPanic>> {
        use crate::selected_tracer_event::SelectedTracerEventProgress as Progress;
        use crate::task::PendingResidentOrdinarySendTrace as Trace;
        if !self.process_request_send_may_publish(sender) {
            return Ok(RustHostSendTraceAdvance::Cancelled);
        }
        match self.commit_selected_channel_reply_after_loan(pending) {
            Ok(true) => return Ok(RustHostSendTraceAdvance::ChannelCommitted),
            // Cleanup capacity refusal precedes all channel publication effects.
            Err(None) => return Ok(RustHostSendTraceAdvance::Pending),
            Err(incident @ Some(_)) => return Err(incident),
            Ok(false) => {}
        }
        let crate::task::PendingResidentSend::Prepared { ordinary, .. } = pending else {
            return Ok(RustHostSendTraceAdvance::Pending);
        };
        if ordinary.iter().any(|entry| {
            matches!(
                entry,
                Trace::RoutedPort(_) | Trace::PortBatch { .. } | Trace::PortBatched(_)
            )
        }) {
            let Some(table) = port_table else {
                return Err(None);
            };
            if self
                .advance_selected_send_port_trace_prefix(sender, table, ordinary)
                .map_err(Some)?
            {
                return Ok(RustHostSendTraceAdvance::Pending);
            }
        }
        let Some(index) = ordinary.iter().position(|entry| {
            matches!(
                entry,
                Trace::CustomRecipe { .. } | Trace::ModuleEvent(_) | Trace::CallbackReady(_)
            )
        }) else {
            return Ok(RustHostSendTraceAdvance::Pending);
        };
        let callback = matches!(ordinary[index], Trace::CallbackReady(_));
        let Some((context, scheduler_id)) = self.selected_tracer_runtime() else {
            return Err(None);
        };
        let mut event = pending
            .take_custom_trace_event_at(index, scheduler_id)
            .expect("the exact host custom route is qualified before extraction");
        let outcome = if callback {
            self.record_process_request_send_publication(sender);
            let mut environment = crate::SchedulerResourceCallbackEnv::new(self);
            event.advance(&context, &mut environment, 256)
        } else {
            Ok(event.prepare(256))
        };
        let complete = matches!(outcome, Ok(Ok(Progress::Complete { .. })));
        let failed = !matches!(outcome, Ok(Ok(_)));
        if failed || (callback && complete) {
            pending.restore_custom_trace_event(index, Trace::Dropped);
            let mut incident = outcome.err();
            if let Err(later) = event.retire() {
                if incident.is_none() {
                    incident = Some(later);
                } else {
                    crate::host_attachment::retire_panic_contained(later);
                }
            }
            if failed || incident.is_some() {
                Err(incident)
            } else {
                Ok(RustHostSendTraceAdvance::Pending)
            }
        } else {
            let event = if callback {
                Trace::CallbackReady(event)
            } else if complete {
                Trace::PreparedModuleEvent(event)
            } else {
                Trace::ModuleEvent(event)
            };
            pending.restore_custom_trace_event(index, event);
            Ok(RustHostSendTraceAdvance::Pending)
        }
    }

    #[cfg(feature = "beam")]
    fn retire_rust_host_send_session(
        &mut self,
        pid: &DreamPid,
        purpose: crate::host_attachment::RustHostEffectPurpose,
        request: dreamvm_process::ResidentSendSourceDetachRequest,
    ) -> Option<crate::host_attachment::HostPanic> {
        let session = match purpose {
            crate::host_attachment::RustHostEffectPurpose::Live => self
                .with_resident_mut(pid, |process| {
                    process.take_resident_send_source_detach(request).ok()
                })
                .flatten(),
            crate::host_attachment::RustHostEffectPurpose::TerminalCallback => {
                let mut claim = claim_deferred_selected_owner_exit(&mut self.residents, pid)
                    .ok()
                    .flatten()?;
                let session = claim
                    .lease
                    .as_mut()
                    .expect("callback retains its resident")
                    .process_mut()
                    .take_resident_send_source_detach(request)
                    .ok();
                drop(claim);
                session
            }
        };
        session.and_then(retire_selected_send_values)
    }

    #[cfg(feature = "beam")]
    #[allow(
        clippy::too_many_arguments,
        reason = "the original host purpose, route and source session survive each bounded step "
    )]
    fn drive_rust_host_send_reprice(
        &mut self,
        pid: DreamPid,
        directory: dreamvm_process::DirectoryGeneration,
        key: HostAttachmentKey,
        purpose: crate::host_attachment::RustHostEffectPurpose,
        request: dreamvm_process::ResidentSendSourceDetachRequest,
        mut pending: crate::task::PendingResidentSend,
        phase: crate::host_attachment::RustHostSendRepricePhase,
    ) -> RustHostSelectedSendDrive {
        use crate::host_attachment::{
            PendingSelectedRustHostSend, PendingSelectedRustHostSendState,
            RustHostSendRepricePhase as Phase,
        };
        use crate::task::{PendingResidentSend, PendingResidentSendPayload};
        use dreamvm_interp::SelectedSendFailure as Failure;
        let vm = self.vm_registries.clone();
        let (state, residents, native_owner) = match self.split_rust_host_gc_owner_for_source(
            &pid,
            directory,
            purpose,
            Some(key),
            None,
        ) {
            Ok(parts) => parts,
            Err(_) => {
                return self.restore_rust_host_selected_send(
                    pid,
                    directory,
                    key,
                    PendingSelectedRustHostSend::from_state_for(
                        purpose,
                        PendingSelectedRustHostSendState::Repricing {
                            request,
                            pending,
                            phase,
                        },
                    ),
                );
            }
        };
        if native_owner.attachment_key() != key || native_owner.receive_trace_pending() {
            return self.restore_rust_host_selected_send(
                pid,
                directory,
                key,
                PendingSelectedRustHostSend::from_state_for(
                    purpose,
                    PendingSelectedRustHostSendState::Repricing {
                        request,
                        pending,
                        phase,
                    },
                ),
            );
        }
        let mut admitted = match purpose {
            crate::host_attachment::RustHostEffectPurpose::Live => residents
                .lease_pid(&pid)
                .ok()
                .flatten()
                .map(RustHostSendLease::Live),
            crate::host_attachment::RustHostEffectPurpose::TerminalCallback => {
                claim_deferred_selected_owner_exit(residents, &pid)
                    .ok()
                    .flatten()
                    .map(RustHostSendLease::Callback)
            }
        };
        let Some(mut lease) = admitted.take() else {
            drop(admitted);
            return self.restore_rust_host_selected_send(
                pid,
                directory,
                key,
                PendingSelectedRustHostSend::from_state_for(
                    purpose,
                    PendingSelectedRustHostSendState::Repricing {
                        request,
                        pending,
                        phase,
                    },
                ),
            );
        };
        drop(admitted);
        let term_lease = state.term_domain_lease();
        let mut cancellation = None;
        let mut retired_label = None;
        let mut retired_event = None;
        let result = lease.with_gc_scope(key, |process, mut heap, _store| {
            let PendingResidentSend::Prepared {
                seq_trace,
                payload: PendingResidentSendPayload::Ready(delivery, observation),
                ..
            } = &mut pending
            else {
                return Err(Failure::StaleRequest);
            };
            let context = dreamvm_process::ProcessTermContext::new(&mut heap);
            match phase {
                Phase::Start => {
                    let token = process
                        .with_resident_send_source_detach_mut(request, |session| {
                            session.native_send_acceptance().map(|(_, token)| token)
                        })
                        .map_err(|_| Failure::StaleRequest)?
                        .ok_or(Failure::StaleRequest)?;
                    let stale = !token && delivery.selected_send_has_token();
                    let mut purposes = Vec::new();
                    let has_token = delivery.selected_send_has_token() && !stale;
                    if purposes
                        .try_reserve_exact(1 + usize::from(has_token))
                        .is_err()
                    {
                        return Ok(Some(Phase::Start));
                    }
                    purposes.push(dreamvm_term::SelectedSendCopyRole::PayloadLitopt);
                    if has_token {
                        purposes.push(dreamvm_term::SelectedSendCopyRole::Ordinary);
                    }
                    let mut roles = delivery.take_selected_send_roles();
                    let label =
                        stale.then(|| roles.pop().expect("a stale native token retains its label"));
                    match context
                        .start_selected_owned_send_preparation(term_lease, &mut roles, purposes)
                    {
                        Ok(mut preparation) => {
                            preparation.retain_previous_observation(
                                observation
                                    .pop()
                                    .expect("the original native observation remains selected"),
                            );
                            process
                                .with_resident_send_source_detach_mut(request, |session| {
                                    session.install_native_owned_preparation(preparation)
                                })
                                .map_err(|_| Failure::StaleRequest)?;
                            if let Some(label) = label {
                                delivery.reset_selected_send_token();
                                retired_label = Some(label);
                                retired_event = seq_trace.take();
                            }
                            Ok(Some(Phase::Running))
                        }
                        Err(error) => {
                            if let Some(label) = label {
                                roles.push(label);
                            }
                            delivery.restore_selected_send_roles(roles);
                            if crate::root_inventory::cohort_detach_allocation_failure(&error) {
                                Ok(Some(Phase::Start))
                            } else {
                                Err(Failure::Detach)
                            }
                        }
                    }
                }
                Phase::Running => {
                    let step = process
                        .with_resident_send_source_detach_mut(request, |session| {
                            context.advance_selected_owned_send_preparation_with_budget(
                                term_lease,
                                session
                                    .native_owned_preparation_mut()
                                    .expect("the native reprice child remains installed"),
                                crate::process_kernel::REQUEST_SERVICE_WORK,
                            )
                        })
                        .map_err(|_| Failure::StaleRequest)?;
                    let reductions = u64::try_from(step.work_performed).unwrap_or(u64::MAX);
                    process.reductions = process.reductions.saturating_add(reductions);
                    if let Some(vm) = &vm {
                        vm.runtime_metrics.add_reductions(reductions);
                    }
                    match step.result {
                        Ok(dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Pending) => {
                            Ok(Some(Phase::Running))
                        }
                        Err(error) => Ok(Some(Phase::Failed(error))),
                        Ok(dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Ready) => {
                            let finish = process
                                .with_resident_send_source_detach_mut(request, |session| {
                                    context.finish_selected_owned_send_preparation(
                                        term_lease,
                                        session
                                            .native_owned_preparation_mut()
                                            .expect("the native reprice child remains installed"),
                                    )
                                })
                                .map_err(|_| Failure::StaleRequest)?;
                            let reductions =
                                u64::try_from(finish.work_performed).unwrap_or(u64::MAX);
                            process.reductions = process.reductions.saturating_add(reductions);
                            if let Some(vm) = &vm {
                                vm.runtime_metrics.add_reductions(reductions);
                            }
                            match finish.result {
                                Err(error) => Ok(Some(Phase::Failed(error))),
                                Ok((roles, replacement)) => {
                                    delivery.restore_selected_send_roles(roles);
                                    observation.push(replacement);
                                    let child = process
                                        .with_resident_send_source_detach_mut(request, |session| {
                                            session.take_native_owned_preparation()
                                        })
                                        .map_err(|_| Failure::StaleRequest)?
                                        .expect(
                                            "the completed native reprice child remains installed",
                                        );
                                    cancellation = Some(child.into_cancellation());
                                    Ok(None)
                                }
                            }
                        }
                    }
                }
                Phase::Failed(error) => {
                    let child = process
                        .with_resident_send_source_detach_mut(request, |session| {
                            session.take_native_owned_preparation()
                        })
                        .map_err(|_| Failure::StaleRequest)?
                        .expect("the failed native reprice child remains installed");
                    let (roles, previous, retired) = child.into_retry();
                    delivery.restore_selected_send_roles(roles);
                    observation.push(
                        previous.expect("the failed native reprice retains its old observation"),
                    );
                    cancellation = Some(retired);
                    if crate::root_inventory::cohort_detach_allocation_failure(&error) {
                        Ok(Some(Phase::Start))
                    } else {
                        Err(Failure::Detach)
                    }
                }
            }
        });
        lease.finish();
        let mut incident = retire_selected_send_values((retired_label, retired_event));
        if let Some(cancellation) = cancellation
            && let Err(later) = cancellation.retire()
        {
            retain_first_panic(Err(later), &mut incident);
        }
        let result = match result {
            Ok(result) => result,
            Err(_) => Err(Failure::StaleRequest),
        };
        if result.is_err()
            && let Some(later) = self.retire_rust_host_send_session(&pid, purpose, request)
        {
            retain_first_panic(Err(later), &mut incident);
        }
        let next = match result {
            Ok(Some(phase)) => PendingSelectedRustHostSendState::Repricing {
                request,
                pending,
                phase,
            },
            Ok(None) => PendingSelectedRustHostSendState::Prepared(pending),
            Err(failure) => {
                return Self::fatal_rust_host_selected_send(
                    PendingSelectedRustHostSend::from_state_for(
                        purpose,
                        PendingSelectedRustHostSendState::Repricing {
                            request,
                            pending,
                            phase: Phase::Start,
                        },
                    ),
                    failure,
                    incident.is_some(),
                    incident,
                );
            }
        };
        if let Some(incident) = incident {
            return Self::fatal_rust_host_selected_send(
                PendingSelectedRustHostSend::from_state_for(purpose, next),
                Failure::Publication,
                true,
                Some(incident),
            );
        }
        self.restore_rust_host_selected_send(
            pid,
            directory,
            key,
            PendingSelectedRustHostSend::from_state_for(purpose, next),
        )
    }

    #[cfg(feature = "beam")]
    fn restore_rust_host_selected_send(
        &mut self,
        pid: DreamPid,
        directory: dreamvm_process::DirectoryGeneration,
        key: HostAttachmentKey,
        pending: crate::host_attachment::PendingSelectedRustHostSend,
    ) -> RustHostSelectedSendDrive {
        let detach_request = pending.detach_request();
        match self
            .host_attachments
            .restore_selected_send(&pid, directory, key, pending)
        {
            Ok(()) => RustHostSelectedSendDrive::Retry,
            Err(pending) => {
                if let Some(request) = detach_request {
                    let session = self
                        .with_resident_mut(&pid, |process| {
                            process.take_resident_send_source_detach(request).ok()
                        })
                        .flatten();
                    if let Some(session) = session
                        && let Some(incident) = retire_selected_send_values(session)
                    {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
                Self::fatal_rust_host_selected_send(
                    pending,
                    dreamvm_interp::SelectedSendFailure::StaleRequest,
                    false,
                    None,
                )
            }
        }
    }

    #[cfg(feature = "beam")]
    fn fatal_rust_host_selected_send(
        pending: crate::host_attachment::PendingSelectedRustHostSend,
        failure: dreamvm_interp::SelectedSendFailure,
        mut retirement_incident: bool,
        mut incident: Option<crate::host_attachment::HostPanic>,
    ) -> RustHostSelectedSendDrive {
        if let Some(later) = pending.retire_with_incident() {
            retirement_incident = true;
            if incident.is_none() {
                incident = Some(later);
            } else {
                crate::host_attachment::retire_panic_contained(later);
            }
        }
        RustHostSelectedSendDrive::Fatal {
            failure,
            retirement_incident,
            incident,
        }
    }

    /// Install one exact-generation semantic reply at the HostOp FIFO head.
    #[cfg(feature = "beam")]
    pub(crate) fn accept_selected_rust_host_reply_source(
        &mut self,
        subject: DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        target: dreamvm_messaging::runtime::ReplyTarget,
        source: dreamvm_messaging::SelectedNodeSource,
    ) {
        let pending =
            crate::host_attachment::PendingSelectedRustHostSend::unprepared_reply(target, source);
        let rejected = if self
            .state()
            .pid_directory_handle()
            .directory_generation(&subject)
            != Some(generation)
            || !self.contains_resident(&subject)
        {
            Some(pending)
        } else {
            self.host_attachments
                .install_selected_send(&subject, generation, pending)
                .err()
        };
        if let Some(pending) = rejected
            && let Some(incident) = pending.retire_with_incident()
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }

    /// Accept a scoped native-only reply through the selected send owner.
    #[cfg(not(feature = "beam"))]
    pub(crate) fn accept_selected_rust_host_reply_source(
        &mut self,
        subject: DreamPid,
        generation: DirectoryGeneration,
        target: dreamvm_messaging::runtime::ReplyTarget,
        source: dreamvm_messaging::SelectedNodeSource,
    ) {
        let dest = match target {
            dreamvm_messaging::runtime::ReplyTarget::Pid(pid) => SendDest::LocalPid(pid),
            dreamvm_messaging::runtime::ReplyTarget::Alias(alias_ref) => {
                SendDest::LocalAliasRef { alias_ref }
            }
        };
        self.accept_selected_native_host_send(
            subject,
            Some(generation),
            dest,
            SelectedHostSendSource::from_reply_source(source),
        );
    }

    /// Install one generation-bound semantic host send at the HostOp FIFO
    /// head. Registered-name resolution freezes the exact observed pid before
    /// any source plan is prepared; a missing name has ordinary silent-send
    /// semantics and retires the source without installing a holder.
    #[cfg(feature = "beam")]
    pub(crate) fn accept_selected_rust_host_send_source(
        &mut self,
        subject: DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        dest: SendDest,
        source: dreamvm_node_substrate::SelectedHostSendSource,
    ) {
        self.accept_selected_rust_host_send_source_for(
            subject,
            generation,
            dest,
            source,
            RustHostEffectPurpose::Live,
        );
    }

    #[cfg(feature = "beam")]
    fn accept_selected_rust_host_send_source_for(
        &mut self,
        subject: DreamPid,
        generation: DirectoryGeneration,
        dest: SendDest,
        source: SelectedHostSendSource,
        purpose: RustHostEffectPurpose,
    ) {
        use crate::task::PendingResidentSendTarget;

        let valid = match purpose {
            RustHostEffectPurpose::Live => {
                self.state()
                    .pid_directory_handle()
                    .directory_generation(&subject)
                    == Some(generation)
                    && self.contains_resident(&subject)
            }
            RustHostEffectPurpose::TerminalCallback => {
                self.hosted_callback_close_matches(&subject, generation)
            }
        };
        if !valid {
            drop(source);
            return;
        }

        let target = match dest {
            SendDest::LocalPid(pid) | SendDest::RemotePid(pid) => {
                PendingResidentSendTarget::Pid(pid)
            }
            SendDest::LocalName(name) => {
                let Some(RegName::Pid(target)) =
                    self.state()
                        .whereis_name(&AtomIndex::pack(name.clone(), 0, 0))
                else {
                    drop(source);
                    return;
                };
                PendingResidentSendTarget::Registered { name, target }
            }
            SendDest::RemoteName { node, name } => PendingResidentSendTarget::RemoteRegistered {
                name: AtomIndex::pack(name, 0, 0),
                node: AtomIndex::pack(node.as_atom().clone(), 0, 0),
            },
            SendDest::AliasRef { alias_ref } | SendDest::LocalAliasRef { alias_ref } => {
                PendingResidentSendTarget::Alias(alias_ref)
            }
        };
        let mut pending =
            crate::host_attachment::PendingSelectedRustHostSend::unprepared_host(target, source);
        if purpose == RustHostEffectPurpose::TerminalCallback {
            pending = pending.for_terminal_callback();
        }
        let rejected = self
            .host_attachments
            .install_selected_send(&subject, generation, pending)
            .err();
        if let Some(pending) = rejected
            && let Some(incident) = pending.retire_with_incident()
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }

    /// Freeze one generation-bound native-only host send before preparation.
    #[cfg(not(feature = "beam"))]
    pub(crate) fn accept_selected_rust_host_send_source(
        &mut self,
        subject: DreamPid,
        generation: DirectoryGeneration,
        dest: SendDest,
        source: SelectedHostSendSource,
    ) {
        self.accept_selected_native_host_send(subject, Some(generation), dest, source);
    }

    pub(crate) fn accept_hosted_callback_send_source(
        &mut self,
        subject: DreamPid,
        generation: DirectoryGeneration,
        dest: SendDest,
        source: SelectedHostSendSource,
    ) {
        #[cfg(feature = "beam")]
        self.accept_selected_rust_host_send_source_for(
            subject,
            generation,
            dest,
            source,
            RustHostEffectPurpose::TerminalCallback,
        );
        #[cfg(not(feature = "beam"))]
        self.accept_selected_native_host_send_for(
            subject,
            Some(generation),
            dest,
            source,
            RustHostEffectPurpose::TerminalCallback,
        );
    }

    /// Install one exact-generation callback-owned hosted-exit source at the
    /// HostOp FIFO head.
    pub(crate) fn accept_selected_rust_host_exit_source(
        &mut self,
        subject: DreamPid,
        generation: dreamvm_process::DirectoryGeneration,
        source: dreamvm_node_substrate::SelectedHostedExitSource,
        ack: Option<dreamvm_node_substrate::SelectedHostedExitAck>,
    ) {
        let pending = crate::host_attachment::PendingSelectedHostedExit::source(source, ack);
        let rejected = if self
            .state()
            .pid_directory_handle()
            .directory_generation(&subject)
            != Some(generation)
            || !self.contains_resident(&subject)
        {
            Some(pending)
        } else {
            self.host_attachments
                .install_selected_hosted_exit(&subject, generation, pending)
                .err()
        };
        drop(rejected);
    }

    /// Answer the original native owner's ordered process-information request.
    #[cfg(feature = "beam")]
    pub(crate) fn complete_rust_host_selected_introspect(
        &mut self,
        pid: &DreamPid,
        port_table: Option<&dreamvm_port::PortTable>,
    ) -> Result<bool, SelectedIntrospectTargetBuildFailure> {
        use dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure as ImportPreparationFailure;

        let trace_vm = self.vm_registries.clone();
        let Some((directory, key)) = self.host_attachments.active_identity(pid) else {
            return Err(SelectedIntrospectTargetBuildFailure::Retry);
        };
        let Ok((state, residents, native_owner)) = self.split_rust_host_gc_owner(
            pid,
            directory,
            crate::host_attachment::RustHostEffectPurpose::Live,
        ) else {
            return Err(SelectedIntrospectTargetBuildFailure::Retry);
        };
        let Some(mut lease) = residents
            .lease_pid(pid)
            .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?
        else {
            return Ok(false);
        };
        let term_lease = state.term_domain_lease();
        let atom_table = state.atom_table();
        let registered_name = state.registered_name(pid);
        let local_node = state.local_node();
        let source_preparation =
            lease.with_rust_host_gc_scope(key, |process, mut heap_scope, mut store_roots| {
                let Some(request) = process
                    .rare_opt()
                    .and_then(|rare| rare.pending_introspect.first())
                else {
                    return Ok::<_, SelectedIntrospectTargetBuildFailure>(false);
                };
                if process.has_selected_taskless_introspect_source() {
                    return Ok(true);
                }
                let Some(source) = request.items.selected_owned_source() else {
                    return Ok(true);
                };
                let import_plan = PreparedTermBuildPlan::build(1, |builder, roots| {
                    let source = builder.existing(
                        roots
                            .first()
                            .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                    )?;
                    builder.select_result(source)
                })
                .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?;
                process
                    .begin_selected_taskless_introspect_source(heap_scope.nil())
                    .map_err(|_| SelectedIntrospectTargetBuildFailure::Fatal)?;
                let plan = RootCountPlan::rust_host(process);
                let authorities = RustHostResidentRootAuthorities {
                    state: state.gc_root_authorities(),
                    store: store_roots.reborrow(),
                };
                let scope =
                    RootScope::split_rust_host(process, authorities, native_owner.reborrow());
                let inventory = RustHostRootInventory::new(scope, plan);
                let mut retained_zero_roots = None;
                let (prepared, preparation_failure) = match heap_scope
                    .prepare_same_vm_owned_term_term_build(
                        term_lease,
                        vec![source],
                        import_plan,
                        |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                        |admission| {
                            let inventory = inventory.admit(admission).map_err(|_| ())?;
                            let (roots, zero_roots) = inventory.into_process_region_install_parts();
                            retained_zero_roots = Some(zero_roots);
                            Ok::<_, ()>(roots)
                        },
                    ) {
                    Ok(prepared) => (Some(prepared), None),
                    Err(failure) => (None, Some(failure)),
                };
                if let Some(failure) = preparation_failure {
                    // End the complete root loan before restoring process-owned state.
                    drop(prepared);
                    drop(retained_zero_roots);
                    match failure {
                        ImportPreparationFailure::Inventory(_)
                        | ImportPreparationFailure::Build(_)
                        | ImportPreparationFailure::TermDomain(_)
                        | ImportPreparationFailure::RootScratchAllocationFailure
                        | ImportPreparationFailure::EncodeFenced => {
                            process.clear_selected_taskless_introspect_source();
                            return Err(SelectedIntrospectTargetBuildFailure::Retry);
                        }
                    }
                }
                let prepared = prepared.expect("successful preparation retains its installer");

                let retained_zero_roots = retained_zero_roots
                    .expect("a taskless introspection source import admitted its inventory");
                let commit = match prepared.install() {
                    Ok(commit) => commit,
                    Err(_) => {
                        drop(retained_zero_roots);
                        process.clear_selected_taskless_introspect_source();
                        return Err(SelectedIntrospectTargetBuildFailure::Retry);
                    }
                };
                let (built, _objects, _words, _retirement_incident) = commit.into_parts();
                drop(retained_zero_roots);
                process
                    .selected_taskless_introspect_source_partition()
                    .map_err(|_| SelectedIntrospectTargetBuildFailure::Fatal)?
                    .publish(built);
                Ok(true)
            });
        match source_preparation {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => {
                lease
                    .restore_origin()
                    .map_err(|_| SelectedIntrospectTargetBuildFailure::Fatal)?;
                return Ok(false);
            }
            Ok(Err(failure)) => {
                lease
                    .restore_origin()
                    .map_err(|_| SelectedIntrospectTargetBuildFailure::Fatal)?;
                return Err(failure);
            }
            Err(_) => {
                lease
                    .restore_origin()
                    .map_err(|_| SelectedIntrospectTargetBuildFailure::Fatal)?;
                return Err(SelectedIntrospectTargetBuildFailure::Retry);
            }
        }
        let mut detach_retirement = None;
        let transaction = lease.with_rust_host_gc_scope(key,
                |process,
                 mut heap_scope,
                 mut store_roots|
                 -> Result<
                    Option<SelectedIntrospectCompletion>,
                    SelectedIntrospectTargetBuildFailure,
                > {
                    let Some((items, observed_status)) = process
                        .rare_opt()
                        .and_then(|rare| rare.pending_introspect.first())
                        .map(|request| {
                            (
                                request.items.clone(),
                                request.observed_status.clone().expect(
                                    "an admitted introspection request retains its target status",
                                ),
                            )
                        })
                    else {
                        return Ok(None);
                    };
                    if let dreamvm_resources::IntrospectItems::TraceInfo { session } = items {
                        let snapshot = trace_vm.as_deref().map_or(
                            Err(dreamvm_resources::ResidentTraceInfoFailure::Unavailable),
                            |vm| dreamvm_bif_erlang::trace::selected_process_trace_info_snapshot(vm, &process.pid, session),
                        );
                        let request = process.rare_mut().pending_introspect.remove(0);
                        let (reply, source) = request.select_trace_info(snapshot);
                        return Ok(Some(SelectedIntrospectCompletion::new(reply, source)));
                    }
                    let mut parsed =
                        parse_taskless_selected_introspect_request(process, &mut heap_scope, &items)
                            .map_err(|_| SelectedIntrospectTargetBuildFailure::Fatal)?;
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
                    let mut snapshot = process.selected_process_info_snapshot_fields_at(
                        observation, &observed_status, selected_process_info_fields(&parsed),
                    );
                    complete_selected_introspect_snapshot(&mut snapshot, &heap_scope, &parsed, port_table, state)
                        .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?;
                    let mut pins = std::mem::take(&mut parsed.pins);
                    let empty_dictionary = dreamvm_term::ResidentProcessDictionary::default();
                    let process_dictionary = process
                        .native_process_dictionary()
                        .unwrap_or(&empty_dictionary);
                    let dictionary = dreamvm_interp::prepare_process_dictionary_introspection(
                        process_dictionary,
                        &mut heap_scope,
                        &parsed,
                        &mut pins,
                        snapshot.sensitive,
                    ).map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?;
                    let execution = dreamvm_interp::SelectedIntrospectExecutionSnapshot {
                        debugger_plan: None,
                        current: None,
                        current_location: None,
                        frames: Vec::new(),
                        backtrace: Vec::new(),
                        stack_size: 0,
                        catch_level: 0,
                        dictionary: dictionary.dictionary,
                        label_pin: dictionary.label_pin,
                        lookup_value_pins: dictionary.lookup_value_pins,
                    };
                    let include_messages = !snapshot.sensitive
                        && parsed.keys.iter().any(|key| {
                            matches!(key, dreamvm_interp::SelectedIntrospectParsedKey::Atom(name) if name.as_str() == "messages")
                        });
                    let include_seq_trace = parsed.keys.iter().any(|key| {
                        matches!(key, dreamvm_interp::SelectedIntrospectParsedKey::Atom(name) if name.as_str() == "sequential_trace_token")
                    });
                    let (process_pins, message_pins, seq_trace) = process
                        .selected_process_info_pins(
                            &mut heap_scope,
                            pins.len(),
                            include_messages,
                            include_seq_trace,
                        )
                        .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?;
                    pins.extend(process_pins);
                    let (build_plan, _work_reductions) = if matches!(items, dreamvm_resources::IntrospectItems::ProcessDisplay) {
                        prepare_selected_process_display_plan("badarg").map(|plan| (plan, 0))
                    } else {
                        prepare_selected_introspect_plan(
                        parsed,
                        execution,
                        snapshot,
                        registered_name,
                        local_node,
                        message_pins,
                        seq_trace,
                        pins.len(),
                    )
                    }
                    .map_err(|_| SelectedIntrospectTargetBuildFailure::Retry)?;
                    let (detached, retirement_incident) = build_selected_introspect_result(
                        &mut heap_scope,
                        term_lease,
                        atom_table,
                        build_plan,
                        pins,
                        &mut detach_retirement,
                    )?;
                    let request = process.rare_mut().pending_introspect.remove(0);
                    let keep_source = request.reply.is_process_info_message();
                    let completion = SelectedIntrospectCompletion::from_result(request, detached);
                    if !keep_source {
                        process.clear_selected_taskless_introspect_source();
                    }
                    Ok(Some(completion.with_retirement_incident(retirement_incident)))
                },
            );
        let restored = lease.restore_origin();
        if let Some(cancellation) = detach_retirement.take()
            && let Err(incident) = cancellation.retire()
        {
            return Err(SelectedIntrospectTargetBuildFailure::Contained(incident));
        }
        let transaction = match transaction {
            Ok(transaction) => transaction,
            Err(_) => {
                return if restored.is_err() {
                    Err(SelectedIntrospectTargetBuildFailure::Fatal)
                } else {
                    Err(SelectedIntrospectTargetBuildFailure::Retry)
                };
            }
        };
        let completion = match transaction {
            Ok(Some(completion)) => Some(completion),
            Ok(None) => None,
            Err(failure) => {
                return if restored.is_err() {
                    Err(SelectedIntrospectTargetBuildFailure::Fatal)
                } else {
                    Err(failure)
                };
            }
        };
        let completion = completion
            .map(|completion| self.prepare_selected_introspect_completion(pid, completion))
            .transpose()?;
        let settled = completion
            .map(|completion| {
                self.with_resident_owner(|owner| {
                    commit_selected_introspect_completion(owner, completion)
                })
            })
            .transpose();
        match (restored, settled) {
            (_, Err(incident)) => Err(SelectedIntrospectTargetBuildFailure::Contained(incident)),
            (Err(_), Ok(_)) => Err(SelectedIntrospectTargetBuildFailure::Fatal),
            (Ok(()), Ok(Some(()))) => Ok(true),
            (Ok(()), Ok(None)) => Ok(false),
        }
    }

    /// Drive selected Rust hosts through the sole current-resident term scope.
    ///
    /// A token-carrying take stops before user code. The next pass resolves,
    /// prepares, and publishes its receive event; callback dispatch therefore
    /// cannot precede the event or repeat the mailbox removal. If an owner exit
    /// was selected meanwhile, settlement releases that inventoried terminal
    /// and a later scheduler phase closes the host before its retained callback.
    /// Advance the original global native send and exit FIFO heads.
    pub(crate) fn advance_selected_rust_host_operations(
        &mut self,
        #[cfg(feature = "beam")] mut port_table: Option<&mut dreamvm_port::PortTable>,
    ) -> bool {
        // A semantic send is the HostOp FIFO head. Advance it before any
        // callback can run. Retry retains the exact holder and nominates a
        // later host-service pass; a fatal source has already been retired and
        // must select owner exit before the attachment can dispatch user code.
        let mut progressed = false;
        #[cfg(feature = "beam")]
        if let Some((pid, _, _)) = self.selected_rust_host_send_identity() {
            let (request_progressed, _, request_work) = self.service_process_request(&pid);
            progressed |= request_progressed || request_work != 0;
        }
        if let Some((pid, directory, key)) = self.selected_rust_host_exit_identity() {
            #[cfg(feature = "beam")]
            self.with_gc_seat_mut(&pid, |seat| {
                if let Some(pending) = seat.as_mut().and_then(|seat| seat[0].as_mut()) {
                    pending.cancel_source_for_terminal();
                }
            });
            #[cfg(not(feature = "beam"))]
            if let Ok(Some(mut lease)) = self.residents.lease_pid(&pid) {
                lease.body_mut().pending_gc.take();
                lease
                    .restore_origin()
                    .expect("native owner exit cancels its original GC seat");
            }
            match self.drive_rust_host_selected_exit(&pid, directory, key) {
                RustHostSelectedExitDrive::Installed | RustHostSelectedExitDrive::Retry => {
                    progressed = true;
                }
                RustHostSelectedExitDrive::Retired => {
                    self.finish_selected_rust_host_fatal(
                        &pid,
                        dreamvm_rust_process::RustHostFatalExit::Closed,
                    );
                    progressed = true;
                }
            }
        }

        #[cfg(feature = "beam")]
        if let Some((pid, directory, key)) = self.selected_rust_host_send_identity() {
            // Only finite successful phase changes continue here. Refusals and
            // detach slices still return to the existing scheduler retry wait.
            let outcome = loop {
                match self.drive_rust_host_selected_send(
                    port_table.as_deref_mut(),
                    &pid,
                    directory,
                    key,
                ) {
                    RustHostSelectedSendDrive::PhaseAdvanced => continue,
                    outcome => break outcome,
                }
            };
            match outcome {
                RustHostSelectedSendDrive::PhaseAdvanced => {
                    unreachable!("phase loop consumes advances")
                }
                RustHostSelectedSendDrive::SystemLimit => {
                    let selected = self
                        .select_owned_replacement_host_exit(
                            &pid,
                            OwnedTerm::portable_atom(erly_symbols::Atom::known("system_limit")),
                        )
                        .expect("an atom-cap terminal retains exact Rust-host authority");
                    match selected {
                        ResidentTerminalStart::Ready(selected) => {
                            self.finish_selected_resident_terminal(selected)
                        }
                        ResidentTerminalStart::Prepared(prepared) => {
                            self.finish_prepared_selected_resident_terminal(prepared)
                        }
                        ResidentTerminalStart::Missing | ResidentTerminalStart::Deferred => {}
                    }
                    progressed = true;
                }
                RustHostSelectedSendDrive::Installed => {
                    self.finish_process_request_send(&pid);
                    progressed = true;
                }
                RustHostSelectedSendDrive::Retry => {
                    progressed = true;
                }
                RustHostSelectedSendDrive::Fatal {
                    failure,
                    retirement_incident,
                    incident,
                } => {
                    let fatal =
                        rust_host_selected_send_fatal_exit(failure, retirement_incident, incident);
                    self.finish_selected_rust_host_fatal(&pid, fatal);
                    progressed = true;
                }
            }
        }

        progressed
    }

    #[cfg(any(not(feature = "beam"), test))]
    pub(crate) fn drive_rust_host_with(
        &mut self,
        pid: &DreamPid,
        observe: impl FnMut(&'static str, u32, Duration),
    ) -> (bool, Vec<(DreamPid, ExitReason)>, bool) {
        self.drive_rust_host_with_mode(
            pid,
            observe,
            false,
            #[cfg(feature = "beam")]
            None,
        )
    }

    #[cfg(feature = "beam")]
    pub(crate) fn drive_rust_host_with_ports(
        &mut self,
        pid: &DreamPid,
        observe: impl FnMut(&'static str, u32, Duration),
        ports: Option<&mut dreamvm_port::PortTable>,
    ) -> (bool, Vec<(DreamPid, ExitReason)>, bool) {
        self.drive_rust_host_with_mode(pid, observe, false, ports)
    }

    pub(crate) fn service_rust_host_cancellation(&mut self, pid: &DreamPid) -> bool {
        let (_, _, retry) = self.drive_rust_host_with_mode(
            pid,
            |_, _, _| {},
            true,
            #[cfg(feature = "beam")]
            None,
        );
        !retry
            && !self.host_attachments.receive_trace_pending(pid)
            && !self.host_attachments.request_blocks_effect(pid)
    }

    fn drive_rust_host_with_mode(
        &mut self,
        pid: &DreamPid,
        observe: impl FnMut(&'static str, u32, Duration),
        cancellation_only: bool,
        #[cfg(feature = "beam")] mut ports: Option<&mut dreamvm_port::PortTable>,
    ) -> (bool, Vec<(DreamPid, ExitReason)>, bool) {
        use crate::host_attachment::{
            PendingSelectedNativeReceiveSettlement, SelectedHostDriveExit,
            SelectedHostServiceOutcome, SelectedHostServiceWork,
        };

        #[cfg(feature = "beam")]
        if !cancellation_only && self.has_pending_gc_purpose(pid) {
            let native_release = self
                .with_gc_seat(pid, |seat| {
                    seat.as_ref()
                        .and_then(|seat| seat[0].as_ref())
                        .is_some_and(crate::run_loop::PendingGc::is_native_literal_release)
                })
                .unwrap_or(false);
            if native_release {
                let _ = self.complete_rust_host_persistent_literal_release_with_ports(
                    pid,
                    ports.as_deref_mut(),
                );
                return (false, Vec::new(), true);
            }
            if let Err(SelectedSystemTaskService::Contained(incident)) =
                self.advance_rust_host_gc(pid, ports.as_deref_mut(), false)
            {
                self.exit_process_with_contained_incident(pid, ExitReason::SystemLimit, incident);
            }
            if self.has_pending_gc_purpose(pid) {
                return (false, Vec::new(), true);
            }
        }
        #[cfg(not(feature = "beam"))]
        if self.gc_source_is_frozen(pid) {
            self.collect_drained_rust_host_heap(pid);
            if self.gc_source_is_frozen(pid) {
                return (false, Vec::new(), true);
            }
        }
        if let Some(generation) = self.state.pid_directory_handle().directory_generation(pid) {
            self.release_runtime_host_gate_for_effect(pid, generation);
        }
        let (mut progressed, request_retry, request_work) = self.service_process_request(pid);
        progressed |= request_work != 0;
        let mut cancelled_progress = false;
        let (host_progressed, selected_exits, mut retry) = {
            let Self {
                state,
                residents,
                host_attachments,
                #[cfg(feature = "beam")]
                vm_registries,
                ..
            } = self;
            residents
                .claim_current_thread()
                .expect("Rust hosts run only on their resident Store home");
            #[cfg(feature = "beam")]
            let vm_registries = vm_registries.as_deref();
            host_attachments.drive_selected_pid_with_mode(
                pid,
                cancellation_only,
                |pid, work| match work {
                    SelectedHostServiceWork::Drive(host) => {
                        // Selected owner-exit custody outranks user callbacks even
                        // while terminal preparation still retains a live seat.
                        if residents
                            .resident_has_pending_owner_exit(pid)
                            .expect("an installed host retains qualified terminal authority")
                        {
                            return SelectedHostServiceOutcome::Drive(None);
                        }
                        if cancellation_only {
                            // Cancellation mutates only rootless Process
                            // preparation. No heap lease survives into endpoint
                            // retirement or waker/destructor execution.
                            let mut context = ResidentCallbackContext {
                                state: &mut *state,
                                residents: ResidentAccess::Unleased(&mut *residents),
                                current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                                pending_selected_timer_delivery: None,
                            };
                            let mut detach_retirement = None;
                            let stop = ResidentOps::with_callbacks_and_native_mailbox_detach_retirement(&mut context, &ResidentCallbackContext::CALLBACKS, None, &mut detach_retirement, |residents| {
                                match host.service_cancelled_receive(residents) {
                                    Ok(progressed) => {
                                        cancelled_progress |= progressed;
                                        dreamvm_rust_process::SelectedRustProcessDriveStop::MailboxEmpty
                                    }
                                    Err(failure) => dreamvm_rust_process::SelectedRustProcessDriveStop::Fatal(failure),
                                }
                            });
                            if let Some(retirement) = detach_retirement
                                && let Err(payload) = retirement.retire()
                            {
                                crate::host_attachment::retire_panic_contained(payload);
                            }
                            return SelectedHostServiceOutcome::Drive(Some(dreamvm_rust_process::DriveOutcome {
                                messages: 0,
                                detach_work_performed: 0,
                                receive_trace: None,
                                stop,
                            }));
                        }
                        let Some(mut lease) = residents
                            .lease_pid(pid)
                            .expect("an installed Rust host has coherent resident authority")
                        else {
                            return SelectedHostServiceOutcome::Drive(None);
                        };
                        if lease.process().has_deferred_message_builders()
                            || lease.process().ready_persistent_literal_release().is_some()
                            || !lease.startup_drive_allowed()
                            || matches!(
                                lease.process().status,
                                ProcessStatus::Exiting(_) | ProcessStatus::Exited
                            )
                        {
                            lease.finish_parked();
                            return SelectedHostServiceOutcome::Drive(None);
                        }
                        let current_key = LocalPidKey::validated(state.identity_domain(), pid)
                            .expect("an installed Rust host belongs to this VM");
                        let mut detach_retirement = None;
                        let outcome = lease.with_exact_resident(|resident, mut heap_scope| {
                            let (process, metadata) = resident.split();
                            let outcome = {
                                let current = CurrentResident::new(
                                    pid, &current_key, state.identity_domain(), &mut *process,
                                );
                                let term_context =
                                    dreamvm_process::ProcessTermContext::new(&mut heap_scope);
                                let mut context = ResidentCallbackContext {
                                    state: &mut *state,
                                    residents: ResidentAccess::CurrentMetadata { metadata },
                                    current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                                    pending_selected_timer_delivery: None,
                                };
                                ResidentOps::with_callbacks_with_current_heap_and_native_mailbox_detach_retirement(
                                    &mut context,
                                    &ResidentCallbackContext::CALLBACKS,
                                    current,
                                    &term_context,
                                    &mut detach_retirement,
                                    |residents| host.drive(residents),
                                )
                            };
                            if matches!(outcome.stop,
                                dreamvm_rust_process::SelectedRustProcessDriveStop::MessageDispatched)
                            {
                                // Collection follows the consumed owner and must
                                // never replay a dispatched callback on retry.
                                request_rust_host_gc_if_pressured(process, &heap_scope);
                            }
                            outcome
                        });
                        lease.finish_parked();
                        if let Some(retirement) = detach_retirement
                            && let Err(payload) = retirement.retire()
                        {
                            crate::host_attachment::retire_panic_contained(payload);
                        }
                        SelectedHostServiceOutcome::Drive(Some(outcome))
                    }
                    SelectedHostServiceWork::Settle(pending) => {
                        let prepared = match pending {
                            PendingSelectedNativeReceiveSettlement::Native(trace) => {
                                #[cfg(not(feature = "beam"))]
                                {
                                    // The native-only runtime has no system
                                    // sequential tracer registry. The token
                                    // therefore has no receive-event target.
                                    drop(trace);
                                    return SelectedHostServiceOutcome::Settle(Ok(()));
                                }
                                #[cfg(feature = "beam")]
                                {
                                    let Some(vm) = vm_registries else {
                                        return SelectedHostServiceOutcome::Settle(Err(
                                            PendingSelectedNativeReceiveSettlement::Native(trace),
                                        ));
                                    };
                                    let (message, token) = trace.into_parts();
                                    let Some((tracer, recipe)) =
                                    dreamvm_bif_erlang::seq_trace::prepare_selected_receive_event(
                                        vm, pid, message, token,
                                    )
                                else {
                                    return SelectedHostServiceOutcome::Settle(Ok(()));
                                };
                                    (tracer, recipe)
                                }
                            }
                            PendingSelectedNativeReceiveSettlement::Recipe { tracer, recipe } => {
                                (tracer, recipe)
                            }
                        };
                        let (tracer, recipe) = prepared;
                        let route = match state.prepare_resident_delivery_route(&tracer) {
                            Ok(Some(route)) => route,
                            Ok(None) => {
                                drop(recipe);
                                return SelectedHostServiceOutcome::Settle(Ok(()));
                            }
                            Err(()) => {
                                return SelectedHostServiceOutcome::Settle(Err(
                                    PendingSelectedNativeReceiveSettlement::Recipe {
                                        tracer,
                                        recipe,
                                    },
                                ));
                            }
                        };
                        let delivery = match route.prepare_seq_trace_receive(recipe) {
                            Ok(delivery) => delivery,
                            Err(error) => {
                                return SelectedHostServiceOutcome::Settle(Err(
                                    PendingSelectedNativeReceiveSettlement::Recipe {
                                        tracer,
                                        recipe: error.into_recipe(),
                                    },
                                ));
                            }
                        };
                        let mut context = ResidentCallbackContext {
                            state: &mut *state,
                            residents: ResidentAccess::Unleased(&mut *residents),
                            current_disposition: &Cell::new(CurrentLeaseDisposition::Restore),
                            pending_selected_timer_delivery: None,
                        };
                        if let Err(incident) =
                            dreamvm_process::commit_prepared_resident_signal_delivery(
                                &mut context,
                                delivery,
                            )
                        {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                        SelectedHostServiceOutcome::Settle(Ok(()))
                    }
                },
                observe,
            )
        };
        progressed |= host_progressed;
        progressed |= cancelled_progress;
        retry |= (request_retry || self.host_attachments.request_needs_service(pid))
            && (!cancellation_only || self.host_attachments.request_blocks_effect(pid));
        #[cfg(feature = "beam")]
        if self
            .with_resident(pid, |process| {
                process.ready_persistent_literal_release().is_some()
            })
            .unwrap_or(false)
        {
            progressed |= self
                .complete_rust_host_persistent_literal_release_with_ports(pid, ports.as_deref_mut())
                .unwrap_or(false);
            retry |= self
                .with_resident(pid, |process| {
                    process.ready_persistent_literal_release().is_some()
                        && !matches!(
                            process.status,
                            ProcessStatus::Exiting(_) | ProcessStatus::Exited
                        )
                })
                .unwrap_or(false);
        }
        #[cfg(feature = "beam")]
        self.collect_drained_rust_host_heap(pid, ports);
        #[cfg(not(feature = "beam"))]
        self.collect_drained_rust_host_heap(pid);
        retry |= self
            .with_resident(pid, |process| {
                process.flags.gc_request.is_some()
                    && !process.has_deferred_message_builders()
                    && !matches!(
                        process.status,
                        ProcessStatus::Exiting(_) | ProcessStatus::Exited
                    )
            })
            .unwrap_or(false);

        for (pid, selected) in selected_exits {
            match selected {
                SelectedHostDriveExit::OwnerExitReady => {
                    let released = self
                        .residents
                        .release_trace_blocked_owner_exit(&pid, dreamvm_timer::now_ms())
                        .expect("a trace-blocked exit retains exact Store authority");
                    assert!(released, "trace settlement releases its inventoried exit");
                    progressed = true;
                }
                SelectedHostDriveExit::RustFatal(reason) => {
                    self.finish_selected_rust_host_fatal(&pid, reason);
                    progressed = true;
                }
            }
        }
        (progressed, Vec::new(), retry)
    }

    #[cfg(all(test, feature = "beam"))]
    pub(crate) fn drive_rust_hosts_with(
        &mut self,
        #[cfg(feature = "beam")] mut port_table: Option<&mut dreamvm_port::PortTable>,
        mut observe: impl FnMut(&'static str, u32, Duration),
    ) -> (bool, Vec<(DreamPid, ExitReason)>) {
        let mut progressed = self.advance_selected_rust_host_operations(
            #[cfg(feature = "beam")]
            port_table.as_deref_mut(),
        );
        let mut fatal_exits = Vec::new();
        for pid in self.rust_host_pids() {
            #[cfg(feature = "beam")]
            let (step, exits, _) =
                self.drive_rust_host_with_ports(&pid, &mut observe, port_table.as_deref_mut());
            #[cfg(not(feature = "beam"))]
            let (step, exits, _) = self.drive_rust_host_with(&pid, &mut observe);
            progressed |= step;
            fatal_exits.extend(exits);
        }
        (progressed, fatal_exits)
    }

    /// Advance only the original ready native literal-release front.
    /// A completed Major remains recorded in that front while copy retries.
    #[cfg(feature = "beam")]
    #[cfg(test)]
    pub(crate) fn complete_rust_host_persistent_literal_release(
        &mut self,
        pid: &DreamPid,
    ) -> Result<bool, ()> {
        self.complete_rust_host_persistent_literal_release_with_ports(pid, None)
    }

    #[cfg(feature = "beam")]
    pub(crate) fn complete_rust_host_persistent_literal_release_with_ports(
        &mut self,
        pid: &DreamPid,
        mut ports: Option<&mut dreamvm_port::PortTable>,
    ) -> Result<bool, ()> {
        use dreamvm_process::PersistentLiteralReleaseNativePhase as Phase;
        if self.has_pending_gc_purpose(pid) {
            let owns_release = self
                .with_gc_seat(pid, |seat| {
                    seat.as_ref()
                        .and_then(|seat| seat[0].as_ref())
                        .is_some_and(crate::run_loop::PendingGc::is_native_literal_release)
                })
                .unwrap_or(false);
            if !owns_release {
                return Err(());
            }
            match self.advance_rust_host_gc(pid, ports.as_deref_mut(), true) {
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

        let Some((directory, key)) = self.host_attachments.active_identity(pid) else {
            return Err(());
        };
        // Let an already selected send or receive settlement finish before
        // marking. No host callback may start another operation meanwhile.
        if self
            .selected_rust_host_send_identity()
            .is_some_and(|(owner, _, _)| owner == *pid)
            || self
                .selected_rust_host_exit_identity()
                .is_some_and(|(owner, _, _)| owner == *pid)
        {
            return Err(());
        }
        let (state, residents, native_owner) = self
            .split_rust_host_gc_owner(
                pid,
                directory,
                crate::host_attachment::RustHostEffectPurpose::Live,
            )
            .map_err(|_| ())?;
        if native_owner.receive_trace_pending() {
            return Err(());
        }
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
            lease.with_rust_host_literal_release_scope(key, |process, mut heap, mut store| {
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
                    let plan = RootCountPlan::rust_host(process);
                    let authorities = RustHostResidentRootAuthorities {
                        state: state.gc_root_authorities(),
                        store: store.reborrow(),
                    };
                    let scope = RootScope::split_rust_host(
                        process, authorities, native_owner.reborrow(),
                    );
                    let inventory = RustHostRootInventory::new(scope, plan);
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
                                let plan = RootCountPlan::rust_host(process);
                                let authorities = RustHostResidentRootAuthorities {
                                    state: state.gc_root_authorities(),
                                    store: store.reborrow(),
                                };
                                let scope = RootScope::split_rust_host(
                                    process,
                                    authorities,
                                    native_owner.reborrow(),
                                );
                                let inventory = RustHostRootInventory::new(scope, plan);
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
                                        "RustHost literal release preserves its exact semantic root source: {failure:?}"
                                    ),
                                };
                                debug_assert!(
                                    !need.clear_fvalue,
                                    "RustHost execution has no resident exception value"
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

                            let plan = RootCountPlan::rust_host(process);
                            let authorities = RustHostResidentRootAuthorities {
                                state: state.gc_root_authorities(),
                                store: store.reborrow(),
                            };
                            let scope = RootScope::split_rust_host(
                                process,
                                authorities,
                                native_owner.reborrow(),
                            );
                            let inventory = RustHostRootInventory::new(scope, plan);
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
                                    "RustHost literal binding retirement preserves its complete root owner: {failure:?}"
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
                            "native unread release preserves its original complete root owner: {failure:?}"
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
                let plan = RootCountPlan::rust_host(process);
                let authorities = RustHostResidentRootAuthorities {
                    state: state.gc_root_authorities(),
                    store: store.reborrow(),
                };
                let scope =
                    RootScope::split_rust_host(process, authorities, native_owner.reborrow());
                let inventory = RustHostRootInventory::new(scope, plan);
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
                        "native literal copy preserves the complete mature root owner: {failure:?}"
                    ),
                }
            });
        lease
            .restore_origin()
            .expect("native literal release restores exact membership");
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
            match self.advance_rust_host_gc(pid, ports, true) {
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

    /// Reclaim consumed host messages through the retained resident GC seat.
    #[cfg(feature = "beam")]
    fn collect_drained_rust_host_heap(
        &mut self,
        pid: &DreamPid,
        ports: Option<&mut dreamvm_port::PortTable>,
    ) {
        if self.gc_source_is_frozen(pid) && !self.has_pending_gc_purpose(pid) {
            return;
        }
        if let Err(SelectedSystemTaskService::Contained(incident)) =
            self.advance_rust_host_gc(pid, ports, false)
        {
            self.exit_process_with_contained_incident(pid, ExitReason::SystemLimit, incident);
        }
    }

    #[cfg(test)]
    pub(crate) fn collect_drained_rust_host_heaps(&mut self) {
        for pid in self.rust_host_pids() {
            self.collect_drained_rust_host_heap(
                &pid,
                #[cfg(feature = "beam")]
                None,
            );
        }
    }

    /// Native-only composition uses the same collector and its existing
    /// complete native process-word and zero-root holder admission.
    #[cfg(not(feature = "beam"))]
    fn collect_drained_rust_host_heap(&mut self, pid: &DreamPid) {
        let Some((directory, _)) = self.host_attachments.active_identity(pid) else {
            return;
        };
        let accounting = Arc::clone(&self.gc_accounting);
        let Self {
            state,
            residents,
            host_attachments,
            fibers,
            gc_scratch,
            ..
        } = self;
        if native_selected_holder_root_authority(
            ResidentExecutionKind::RustHost,
            pid,
            directory,
            host_attachments,
            fibers,
        )
        .is_none()
        {
            return;
        }
        let Some(mut lease) = residents
            .lease_pid(pid)
            .expect("an active native host has coherent resident authority")
        else {
            return;
        };
        let mut seat = lease.body_mut().pending_gc.take();
        if seat.is_none() && lease.process().flags.gc_request.is_some() {
            let mut slots = Vec::new();
            if slots.try_reserve_exact(1).is_err() {
                lease
                    .restore_origin()
                    .expect("native GC seat refusal restores its resident");
                return;
            }
            slots.push(None);
            seat = Some(
                slots
                    .into_boxed_slice()
                    .try_into()
                    .unwrap_or_else(|_| unreachable!("one admitted native GC seat")),
            );
        }
        let mut phase = seat.as_mut().and_then(|seat| seat[0].take());
        let term_lease = state.term_domain_lease();
        let collected =
            lease.with_native_selected_action_gc_scope(|process, mut heap, mut store, _action| {
                if phase.is_none() {
                    if process.flags.gc_request.is_none()
                        || process.has_deferred_message_builders()
                        || matches!(
                            process.status,
                            ProcessStatus::Exiting(_) | ProcessStatus::Exited
                        )
                    {
                        return None;
                    }
                    phase = Some(dreamvm_gc::ProcessRegionCollectionAdmission::Prepare(
                        dreamvm_gc::ProcessRegionCollectionRequest {
                            kind: if process.flags.gc_request
                                == Some(dreamvm_process::GcRequest::Minor)
                                && heap.observation().minor_gcs < heap.observation().max_minor_gcs
                            {
                                dreamvm_term::RegionSetCollectionKind::Minor
                            } else {
                                dreamvm_term::RegionSetCollectionKind::Full
                            },
                            min_heap_size: process.flags.min_heap_size,
                            capacity: dreamvm_gc::ProcessRegionCollectionCapacity::new(
                                RUST_HOST_GC_RESERVED_WORDS,
                                RUST_HOST_GC_RESERVED_WORDS,
                                0,
                            ),
                            max_heap: dreamvm_gc::ProcessRegionMaxHeapPolicy {
                                limit: process.flags.max_heap_size,
                                kill: process.flags.max_heap_size_kill,
                                include_shared_binaries: process
                                    .flags
                                    .max_heap_size_include_shared_binaries,
                                off_heap_mailbox: process.message_queue_data_off_heap(),
                                check_minor_before_full: false,
                            },
                        },
                    ));
                }
                loop {
                    let holder = native_selected_holder_root_authority(
                        ResidentExecutionKind::RustHost,
                        pid,
                        directory,
                        host_attachments,
                        fibers,
                    )
                    .expect("the exact native owner remains held through collection");
                    let process_off_heap = process.message_queue_data_off_heap();
                    let mut zero_roots = None;
                    let outcome = heap.collect_region_roots_with_scratch(
                        term_lease,
                        None,
                        phase
                            .take()
                            .expect("native collection retains its admission"),
                        gc_scratch,
                        |admission| {
                            let (roots, zero, refresh) = admit_native_selected_process_roots(
                                process,
                                state.gc_root_authorities(),
                                store.reborrow(),
                                holder,
                                admission,
                                NativeSelectedRootOrder::MailboxPrefix,
                            )?;
                            let excluded =
                                process_off_heap.then(|| zero.selected_mailbox_root_range());
                            zero_roots = Some(zero);
                            Ok::<_, NativeSelectedRootAdmissionFailure>((roots, refresh, excluded))
                        },
                    );
                    match outcome {
                        Err((admission, failure)) => match failure {
                            dreamvm_gc::ProcessRegionCollectionFailure::Collection(
                                dreamvm_term::RegionSetCollectionRejection::AllocationFailure,
                            )
                            | dreamvm_gc::ProcessRegionCollectionFailure::Inventory(
                                NativeSelectedRootAdmissionFailure::Allocation,
                            ) => {
                                phase = Some(admission);
                                return None;
                            }
                            failure => panic!(
                                "native collection preserves its original root owner: {failure:?}"
                            ),
                        },
                        Ok(dreamvm_gc::ProcessRegionCollectionOutcome::Deferred(deferred)) => {
                            if deferred.admission.total_words > deferred.admission.limit {
                                if process.flags.max_heap_size_error_logger {
                                    tracing::error!(
                                        total_heap_words = deferred.admission.total_words,
                                        limit_words = deferred.admission.limit,
                                        kill = deferred.admission.kill,
                                        "max_heap_size limit reached"
                                    );
                                }
                                if deferred.admission.kill {
                                    return Some((None, true));
                                }
                            }
                            phase = Some(dreamvm_gc::ProcessRegionCollectionAdmission::Resume(
                                deferred,
                            ));
                        }
                        Ok(dreamvm_gc::ProcessRegionCollectionOutcome::Completed(commit)) => {
                            process
                                .inbox
                                .collection_completed(process.message_queue_data_off_heap());
                            process.take_gc_request();
                            process.reductions = process
                                .reductions
                                .saturating_add(commit.reduction_cost as u64);
                            return Some((
                                Some((commit.retirement_incident, commit.reclaimed_words)),
                                false,
                            ));
                        }
                    }
                }
            });
        if let Some(phase) = phase {
            let mut seat = seat.expect("a retained native collection has an admitted seat");
            seat[0] = Some(phase);
            lease.body_mut().pending_gc = Some(seat);
        }
        lease
            .restore_origin()
            .expect("native host collection restores exact membership");
        let collected = collected.expect("native host collection retains its execution authority");
        if let Some((incident, kill)) = collected {
            if let Some((retirement_incident, reclaimed_words)) = incident {
                accounting.record(reclaimed_words);
                if retirement_incident {
                    tracing::error!(target: "dreamvm_sched::rust_host", "native host collection committed after contained owner retirement panic");
                }
            }
            if kill {
                self.exit_process(pid, ExitReason::Killed);
            }
        }
    }

    #[cfg(all(test, feature = "beam"))]
    pub(crate) fn drive_hosts(&mut self) -> bool {
        let (progressed, fatal_exits) = self.drive_rust_hosts_with(
            #[cfg(feature = "beam")]
            None,
            |_, _, _| {},
        );

        for (pid, reason) in fatal_exits {
            self.terminate_process(&pid, reason);
        }
        #[cfg(feature = "beam")]
        let progressed = progressed | self.drive_file_device_service_with(|_, _, _| {});
        progressed
    }

    /// Drive the same resident-owned Service frontier in native-only composition.
    #[cfg(not(feature = "beam"))]
    pub(crate) fn drive_hosts(&mut self) -> bool {
        let mut progressed = self.advance_selected_rust_host_operations();
        let now = dreamvm_timer::now_ms();
        let candidates = self.residents.pending_len(PendingResidentKind::Service);
        for _ in 0..candidates {
            let Some(observed) = self.residents.pending_service_front() else {
                break;
            };
            if observed.retry.retry_not_before_ms > now {
                self.residents
                    .renew_pending_service_front(
                        &observed,
                        observed.retry.attempt,
                        observed.retry.retry_not_before_ms,
                    )
                    .expect("a deferred native Service retains its original membership");
                continue;
            }
            let pid = observed.pid();
            if self.gc_source_is_frozen(pid) {
                self.collect_drained_rust_host_heap(pid);
            }
            let drained = match self
                .drain_native_selected_resident_staging(pid, ResidentStagedDrainIntent::Service)
            {
                ResidentStagedDrainOutcome::Missing => true,
                ResidentStagedDrainOutcome::Drained {
                    retirement_incident,
                }
                | ResidentStagedDrainOutcome::SignalBoundary {
                    retirement_incident,
                } => {
                    if retirement_incident {
                        tracing::error!(target: "dreamvm_sched::native_service",
                            "native Service source retired after a contained panic");
                    }
                    self.drain_native_process_signals(pid);
                    true
                }
                ResidentStagedDrainOutcome::Parked | ResidentStagedDrainOutcome::PendingSpawn => {
                    false
                }
                #[cfg(feature = "beam")]
                ResidentStagedDrainOutcome::MessageQueueDataConversionRequired => false,
                ResidentStagedDrainOutcome::Fatal(fatal) => {
                    self.finish_resident_staged_fatal(pid, fatal);
                    true
                }
            };
            let mut retry = !drained;
            let mut step = false;
            if drained && self.host_attachments.contains(pid) {
                let (advanced, exits, host_retry) = self.drive_rust_host_with(pid, |_, _, _| {});
                for (pid, reason) in exits {
                    self.terminate_process(&pid, reason);
                }
                step = advanced;
                retry |= host_retry || advanced;
            }
            retry |= self
                .with_resident(pid, |process| {
                    process.has_deferred_message_builders()
                        || process.has_pending_selected_system_tasks()
                })
                .unwrap_or(false);
            if retry {
                let attempt = if step {
                    0
                } else {
                    observed.retry.attempt.saturating_add(1)
                };
                let delay = if step {
                    0
                } else {
                    selected_owner_exit_retry_delay_ms(attempt)
                };
                match self.residents.renew_pending_service_front(
                    &observed,
                    attempt,
                    now.saturating_add(delay),
                ) {
                    Ok(()) | Err(ResidentSeatError::StaleDirectory) => {}
                    Err(error) => {
                        panic!("a native Service retry retains its original owner: {error:?}")
                    }
                }
            } else {
                let _ = self.residents.complete_pending_service_front(&observed);
            }
            progressed |= step;
        }
        progressed
    }
}
