//! Resume destinations and semantic-pair access for yielding BIF slices.

use crate::process_kernel::*;

/// Scheduler disposition of one completed selected yielding slice.
#[cfg(feature = "beam")]
// Preserve the completed or refused move-only terminal inline without
// allocating after effects or during exact-owner restoration.
#[allow(clippy::large_enum_variant)]
pub(crate) enum RunningYieldingSlice {
    /// One bounded slice ended and its continuation is parked again. The
    /// scheduler resumes it in the same slot while reductions remain.
    Yielded,
    TrapInstalled,
    /// A real BEAM trap export is prepared and must enter in a new slot.
    BeamEntered,
    Complete {
        dist_spawn: Option<dreamvm_process::SelectedDistSpawnTicketOutcome>,
    },
}

#[cfg(feature = "beam")]
pub(crate) struct RunningMailboxResumeDestination<'resume, 'scope> {
    pub(crate) resident: &'resume mut ActiveBeamKernelResidentScope<'scope>,
    pub(crate) task: &'resume mut crate::Task,
    pub(crate) heap_scope: &'resume mut dreamvm_gc::ProcessTermScope<'scope>,
    pub(crate) generation: core::num::NonZeroU64,
}

#[cfg(feature = "beam")]
impl dreamvm_error::MailboxResumeDestination for RunningMailboxResumeDestination<'_, '_> {
    fn tuple_arity(
        &mut self,
        path: dreamvm_error::MailboxMessagePath,
    ) -> Result<Option<usize>, dreamvm_error::ResumeFailure> {
        let terms = dreamvm_process::ProcessTermContext::new(self.heap_scope);
        match terms.with_selected_mailbox_await_message(
            self.resident.process(),
            self.generation,
            |message| selected_mailbox_tuple_arity_at(message, path.as_slice()),
        ) {
            Ok(Ok(arity)) => Ok(arity),
            Ok(Err(_)) => Err(dreamvm_error::ResumeFailure::new(
                dreamvm_error::ResumeFailureKind::Build,
                false,
            )),
            Err(_) => Err(dreamvm_error::ResumeFailure::new(
                dreamvm_error::ResumeFailureKind::DestinationUnavailable,
                false,
            )),
        }
    }

    fn atom_identity(
        &mut self,
        path: dreamvm_error::MailboxMessagePath,
    ) -> Result<Option<erly_symbols::Atom>, dreamvm_error::ResumeFailure> {
        let terms = dreamvm_process::ProcessTermContext::new(self.heap_scope);
        match terms.with_selected_mailbox_await_message(
            self.resident.process(),
            self.generation,
            |message| selected_mailbox_atom_at(message, path.as_slice()),
        ) {
            Ok(Ok(atom)) => Ok(atom),
            Ok(Err(_)) => Err(dreamvm_error::ResumeFailure::new(
                dreamvm_error::ResumeFailureKind::Build,
                false,
            )),
            Err(_) => Err(dreamvm_error::ResumeFailure::new(
                dreamvm_error::ResumeFailureKind::DestinationUnavailable,
                false,
            )),
        }
    }

    fn install_mailbox_return(
        &mut self,
        request: dreamvm_error::MailboxResumeRequest,
    ) -> Result<(), dreamvm_error::MailboxResumeRejection> {
        self.resident.install_selected_mailbox_await_return(
            self.task,
            self.heap_scope,
            self.generation,
            request,
        )
    }
}

#[cfg(feature = "beam")]
pub(crate) struct TraceAdmissionReadyRecipe;

#[cfg(feature = "beam")]
impl dreamvm_error::ResumeRecipe for TraceAdmissionReadyRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut dreamvm_error::ResumeContext<'_>,
    ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
        context.resume_trace_admission()
    }
}

#[cfg(feature = "beam")]
pub(crate) struct RunningYieldingResumeDestination<'resume, 'scope> {
    pub(crate) resident: &'resume mut ActiveBeamKernelResidentScope<'scope>,
    pub(crate) task: &'resume mut crate::Task,
    pub(crate) heap_scope: &'resume mut dreamvm_gc::ProcessTermScope<'scope>,
    pub(crate) environment: &'resume crate::Environment,
}

#[cfg(feature = "beam")]
pub(crate) enum RunningYieldingSemanticPairAccess<'loan, 'owner, 'scope> {
    ExactHash(&'loan mut dreamvm_gc::ProcessTermScope<'scope>),
    Comparison(&'loan mut dreamvm_term::RegionSetSemanticPairLoan<'owner>),
}

#[cfg(feature = "beam")]
pub(crate) enum RunningYieldingSemanticPairRootFailure {
    Allocation,
    Other,
}

#[cfg(feature = "beam")]
impl RunningYieldingSemanticPairAccess<'_, '_, '_> {
    fn advance(
        &mut self,
        task: &mut crate::Task,
        resident: &mut ActiveBeamKernelResidentScope<'_>,
        left: dreamvm_error::YieldingRootId,
        right: dreamvm_error::YieldingRootId,
        purpose: dreamvm_error::YieldingSemanticPurpose,
        work_budget: usize,
    ) -> Result<
        (
            dreamvm_term::PreparedMapUpdateCandidateSemanticProgress,
            Option<usize>,
        ),
        dreamvm_error::YieldingResumeFailure,
    > {
        match self {
            Self::ExactHash(scope) => {
                let terms = dreamvm_process::ProcessTermContext::new(scope);
                let lease = resident.context.state.term_domain_lease();
                task.interp
                    .start_or_resume_resident_yielding_semantic_pair(
                        &terms,
                        lease,
                        left,
                        right,
                        purpose,
                        work_budget,
                    )
                    .map(|progress| (progress, None))
            }
            Self::Comparison(loan) => {
                let lease = resident.context.state.term_domain_lease();
                task.interp
                    .start_or_resume_resident_yielding_semantic_pair_with_root_bank_loan(
                        loan,
                        lease,
                        left,
                        right,
                        purpose,
                        work_budget,
                        |_| true,
                    )
                    .map(|step| (step.progress, Some(step.work)))
            }
        }
    }

    fn fulfill(
        &mut self,
        lease: &dreamvm_term::SchedulerTermLease,
        source: dreamvm_interp::ProcessWord,
        generation: u64,
        source_role: usize,
        need: &dreamvm_term::PreparedMapUpdateResidentSemanticRootNeed,
        target: &mut dreamvm_interp::ProcessWord,
    ) -> Result<(), RunningYieldingSemanticPairRootFailure> {
        match self {
            Self::ExactHash(scope) => match (**scope)
                .fulfill_nonmoving_map_update_resident_semantic_root(
                    lease,
                    source,
                    generation,
                    source_role,
                    need,
                    target,
                ) {
                Ok(()) => Ok(()),
                Err(dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure::Resolve(
                    dreamvm_term::PreparedMapUpdateSemanticPlanRejection::Allocation,
                )) => Err(RunningYieldingSemanticPairRootFailure::Allocation),
                Err(_) => Err(RunningYieldingSemanticPairRootFailure::Other),
            },
            Self::Comparison(loan) => {
                match loan.fulfill(lease, source, generation, source_role, need, target) {
                    Ok(()) => Ok(()),
                    Err(dreamvm_term::PreparedMapUpdateSemanticPlanRejection::Allocation) => {
                        Err(RunningYieldingSemanticPairRootFailure::Allocation)
                    }
                    Err(_) => Err(RunningYieldingSemanticPairRootFailure::Other),
                }
            }
        }
    }
}

#[cfg(feature = "beam")]
#[allow(
    clippy::type_complexity,
    reason = "an optional exact tracer endpoint distinguishes process and port absence without a new carrier"
)]
pub(crate) fn selected_trace4_endpoint(
    destination: dreamvm_trace::registry::SelectedTraceDestination,
) -> Result<Option<(Option<DreamPid>, Option<dreamvm_term::Port>)>, ()> {
    use dreamvm_trace::registry::SelectedTraceDestination;
    match destination {
        SelectedTraceDestination::Process(pid) => Ok(Some((Some(pid), None))),
        SelectedTraceDestination::Port(port) => Ok(Some((None, Some(port)))),
        SelectedTraceDestination::Module { module, state } => {
            if module.as_str() != "erl_tracer" {
                return Err(());
            }
            let endpoint = state.trace_state_endpoint().map_err(|_| ())?;
            Ok((endpoint.0.is_some() || endpoint.1.is_some()).then_some(endpoint))
        }
    }
}

/// Resolve only OTP's built-in `erl_tracer` callback. Its enabled/3 discards
/// a dead, foreign, non-endpoint, or self tracer before trace/5 constructs an
/// event. PID liveness is checked by the existing destination route admission;
/// Port liveness is checked here against the exact local table.
#[cfg(feature = "beam")]
pub(crate) fn selected_builtin_port_lifecycle_destination(
    destination: &dreamvm_trace::registry::SelectedTraceDestination,
    tracee: Option<&DreamPid>,
    table: Option<&dreamvm_port::PortTable>,
) -> Result<Option<dreamvm_trace::registry::SelectedTraceDestination>, ()> {
    use dreamvm_trace::registry::SelectedTraceDestination as Destination;
    let resolved = match destination {
        Destination::Process(pid) => Some(Destination::Process(pid.clone())),
        Destination::Port(port) => Some(Destination::Port(port.clone())),
        Destination::Module { module, state } if module.as_str() == "erl_tracer" => {
            let (pid, port) = state.trace_state_endpoint().map_err(|_| ())?;
            match (pid, port) {
                (Some(pid), None) if tracee.is_none_or(|tracee| pid != *tracee) => {
                    Some(Destination::Process(pid))
                }
                (None, Some(port)) => Some(Destination::Port(port)),
                (Some(_), None) | (None, None) => None,
                (Some(_), Some(_)) => return Err(()),
            }
        }
        Destination::Module { .. } => return Err(()),
    };
    if let Some(Destination::Port(port)) = &resolved
        && table
            .ok_or(())?
            .selected_port_home(port)
            .map_err(|_| ())?
            .is_none()
    {
        return Ok(None);
    }
    Ok(resolved)
}

#[cfg(feature = "beam")]
pub(crate) fn selected_builtin_tracer_destination(
    destination: &dreamvm_trace::registry::SelectedTraceDestination,
    tracee: Option<&DreamPid>,
    port_table: Option<&dreamvm_port::PortTable>,
) -> Result<Option<dreamvm_trace::registry::SelectedTraceDestination>, ()> {
    use dreamvm_trace::registry::SelectedTraceDestination as Destination;

    match destination {
        Destination::Process(pid) => Ok(Some(Destination::Process(pid.clone()))),
        Destination::Port(port) => match port_table {
            Some(table) => Ok(table
                .selected_port_home(port)
                .ok()
                .flatten()
                .map(|_| Destination::Port(port.clone()))),
            None => Err(()),
        },
        Destination::Module { module, state } => {
            if module.as_str() != "erl_tracer" {
                return Err(());
            }
            let (pid, port) = state.trace_state_endpoint().map_err(|_| ())?;
            match (pid, port) {
                (Some(pid), None) if tracee.is_none_or(|tracee| pid != *tracee) => {
                    Ok(Some(Destination::Process(pid)))
                }
                (Some(_), None) | (None, None) => Ok(None),
                (None, Some(port)) => match port_table {
                    Some(table) => Ok(table
                        .selected_port_home(&port)
                        .ok()
                        .flatten()
                        .map(|_| Destination::Port(port))),
                    None => Err(()),
                },
                (Some(_), Some(_)) => Err(()),
            }
        }
    }
}

#[cfg(feature = "beam")]
#[allow(
    clippy::result_large_err,
    reason = "route refusal preserves the original encoded trace event for source retry"
)]
pub(crate) fn prepare_routed_port_trace(
    table: &dreamvm_port::PortTable,
    router: Option<&HostOpRouter>,
    event: crate::task::PendingSelectedPortTrace,
) -> Result<crate::task::PendingRoutedPortTrace, crate::task::PendingSelectedPortTrace> {
    let Some(home) = table.selected_port_home(&event.port).ok().flatten() else {
        return Err(event);
    };
    let Some(sender) = router.and_then(|router| router.senders.get(home)).cloned() else {
        return Err(event);
    };
    let (completion, receiver) = std::sync::mpsc::channel();
    let crate::task::PendingSelectedPortTrace {
        port,
        parts,
        first,
        second,
        third,
        encoding,
        flatten,
        ready,
    } = event;
    assert!(
        encoding.is_none() && flatten.is_none(),
        "one complete original encoded trace"
    );
    Ok(crate::task::PendingRoutedPortTrace {
        sender,
        frame: Some(
            dreamvm_node_substrate::selected_port_trace::SelectedPortTraceFrame {
                port,
                domain: table.identity_domain().clone(),
                payload: ready,
                encoded: [first, second, third],
                parts: Some(parts),
                completion: Some(completion),
            },
        ),
        completion: receiver,
        disposition: None,
    })
}

#[cfg(feature = "beam")]
pub(crate) fn prepare_single_selected_trace_port(
    table: &mut dreamvm_port::PortTable,
    port: &dreamvm_term::Port,
    bytes: Vec<u8>,
) -> Result<
    dreamvm_port::PreparedSelectedTracePortBatch,
    (dreamvm_port::SelectedTracePortBatchError, Vec<u8>),
> {
    let mut payloads = Vec::new();
    if payloads.try_reserve_exact(1).is_err() {
        return Err((dreamvm_port::SelectedTracePortBatchError::Storage, bytes));
    }
    payloads.push((port.clone(), bytes));
    table
        .prepare_selected_trace_port_batch(payloads)
        .map_err(|(error, mut payloads)| {
            let (_, bytes) = payloads
                .pop()
                .expect("one refused trace port retains its ETF source");
            (error, bytes)
        })
}

#[cfg(feature = "beam")]
pub(crate) fn selected_trace4_associations_match(
    left: &dreamvm_trace::registry::SelectedTraceeAssociation,
    right: &dreamvm_trace::registry::SelectedTraceeAssociation,
) -> Result<bool, ()> {
    use dreamvm_trace::registry::SelectedTraceeAssociation;

    if let (SelectedTraceeAssociation::Session(a), SelectedTraceeAssociation::Session(b)) =
        (left, right)
        && std::sync::Weak::ptr_eq(a, b)
    {
        return Ok(true);
    }
    match (left.destination(), right.destination()) {
        // Direct PID/Port tracers and explicit {erl_tracer, State} endpoints
        // are the same OTP tracer identity. A non-endpoint old State is
        // disabled by erl_tracer:enabled(trace_status, ...) regardless of its
        // structural equality with the new State, so it cannot cause an
        // already_traced rejection.
        (Some(left), Some(right)) => {
            let old = selected_trace4_endpoint(left)?;
            let new = selected_trace4_endpoint(right)?;
            Ok(old.is_some() && old == new)
        }
        (None, None) => Ok(true),
        _ => Ok(false),
    }
}

#[cfg(feature = "beam")]
impl RunningYieldingResumeDestination<'_, '_> {
    fn install_yielding_plan(
        &mut self,
        plan: PreparedTermBuildPlan,
        local_roots: &[dreamvm_error::YieldingRootId],
        target: dreamvm_error::YieldingBuildTarget,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        #[cfg(all(test, feature = "beam", feature = "test-observability"))]
        bitstring_window_tests::observe_plan(self, local_roots, target);
        #[cfg(all(test, feature = "beam"))]
        subtract_root_tests::before_plan(self, local_roots, target);
        #[cfg(test)]
        if yielding_plan_refusal::refuse_one_plan() {
            return Err(dreamvm_error::YieldingResumeFailure::RootInventory);
        }
        let target = self
            .task
            .interp
            .prepare_resident_yielding_build_target(target)?;
        let (built, relocated) = self.build_plan_with_relocation(plan, local_roots)?;
        self.task
            .interp
            .resident_yielding_build_result_partition(target)
            .publish(built);
        Ok(relocated)
    }

    fn install_ordered_hamt_map(
        &mut self,
        target: dreamvm_interp::PreparedYieldingBuildTarget,
        local_roots: &[dreamvm_error::YieldingRootId],
        hashes: &[u64],
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::YieldingResumeFailure as Failure;
        let pins = self
            .task
            .interp
            .pin_resident_yielding_roots(self.heap_scope, local_roots)?;
        let lease = self.resident.context.state.term_domain_lease();
        if let Some(built) = self
            .heap_scope
            .try_build_ordered_hamt_map(lease, pins, hashes)
            .map_err(|_| Failure::Build)?
        {
            self.task
                .interp
                .resident_yielding_build_result_partition(target)
                .publish(built);
            return Ok(());
        }
        let ordinals = self
            .task
            .interp
            .resident_yielding_root_category_ordinals(local_roots)?;
        let (x_extent, y_extent) = self.task.interp.suspended_execution_root_extents();
        self.task.interp.resident_yielding_root_storage_extent()?;
        let root_plan = RootCountPlan::running(
            self.resident.process(),
            &self.task.interp,
            x_extent,
            y_extent,
            self.task.parked_apply_task(),
        );
        let target_ordinal = root_plan
            .yielding_bif_complete_ordinal(ordinals[0])
            .map_err(|_| Failure::RootInventory)?;
        let mut pairs = Vec::new();
        pairs
            .try_reserve_exact(hashes.len())
            .map_err(|_| Failure::Allocation)?;
        for pair in ordinals[1..].as_chunks::<2>().0 {
            pairs.push((
                root_plan
                    .yielding_bif_complete_ordinal(pair[0])
                    .map_err(|_| Failure::RootInventory)?,
                root_plan
                    .yielding_bif_complete_ordinal(pair[1])
                    .map_err(|_| Failure::RootInventory)?,
            ));
        }
        let outcome = self
            .resident
            .with_running_root_inventory(
                self.task,
                x_extent,
                y_extent,
                root_plan,
                |lease, inventory| {
                    let result = self.heap_scope.build_ordered_hamt_map_with_inventory(
                        lease,
                        hashes,
                        |admission| {
                            let inventory = inventory.admit(admission)?;
                            let (roots, zero) = inventory.into_process_region_install_parts();
                            Ok::<_, crate::root_inventory::RootInventoryAdmissionError>((
                                roots,
                                zero,
                                target_ordinal,
                                pairs.into_boxed_slice(),
                            ))
                        },
                    );
                    result
                        .map(|(zero, retirement_incident)| {
                            drop(zero);
                            retirement_incident
                        })
                        .map_err(|_| Failure::Build)
                },
            )
            .map_err(|_| Failure::RootInventory)?;
        let retirement_incident = outcome?;
        report_running_resident_stateless_build_retirement(
            retirement_incident,
            "yielding canonical HAMT",
        );
        Ok(())
    }

    fn build_plan(
        &mut self,
        plan: PreparedTermBuildPlan,
        local_roots: &[dreamvm_error::YieldingRootId],
    ) -> Result<dreamvm_gc::ProcessBuiltTerm, dreamvm_error::YieldingResumeFailure> {
        self.build_plan_with_relocation(plan, local_roots)
            .map(|(built, _)| built)
    }

    fn build_plan_with_relocation(
        &mut self,
        plan: PreparedTermBuildPlan,
        local_roots: &[dreamvm_error::YieldingRootId],
    ) -> Result<(dreamvm_gc::ProcessBuiltTerm, bool), dreamvm_error::YieldingResumeFailure> {
        // Charge the selected holder walk before qualifying its local pins.
        // The same cohort may fit without admitting unrelated owner roots.
        let pins = match self
            .task
            .interp
            .pin_resident_yielding_roots(self.heap_scope, local_roots)
        {
            Ok(pins) => pins,
            Err(failure) => {
                if let Some(incident) = retire_selected_send_values(plan) {
                    crate::host_attachment::retire_panic_contained(incident);
                    report_running_resident_stateless_build_retirement(
                        true,
                        "yielding tail pin refusal",
                    );
                }
                return Err(failure);
            }
        };
        let lease = self.resident.context.state.term_domain_lease();
        let atom_table = self.resident.context.state.atom_table();
        let pending = match self
            .heap_scope
            .try_term_tail_build(lease, plan, pins, |atom: erly_symbols::Atom| {
                atom_table.intern(atom.as_str())
            })
            .map_err(|failure| {
                if let Some(incident) = retire_selected_send_values(failure) {
                    crate::host_attachment::retire_panic_contained(incident);
                    report_running_resident_stateless_build_retirement(
                        true,
                        "yielding tail refusal",
                    );
                }
                dreamvm_error::YieldingResumeFailure::Build
            })? {
            dreamvm_gc::ProcessRegionTermTailBuildAttempt::Appended(built) => {
                return Ok((built, false));
            }
            dreamvm_gc::ProcessRegionTermTailBuildAttempt::NeedsInventory(pending) => pending,
        };
        self.build_pending_yielding_tail(pending)
            .map(|built| (built, true))
    }

    fn build_pending_yielding_tail(
        &mut self,
        pending: dreamvm_gc::PreparedProcessRegionTermTailBuild,
    ) -> Result<dreamvm_gc::ProcessBuiltTerm, dreamvm_error::YieldingResumeFailure> {
        use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;
        let (x_extent, y_extent) = self.task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(
            self.resident.process(),
            &self.task.interp,
            x_extent,
            y_extent,
            self.task.parked_apply_task(),
        );
        match self.task.interp.resident_yielding_root_storage_extent() {
            Ok(_) => {}
            Err(failure) => {
                if let Some(incident) = retire_selected_send_values(pending) {
                    crate::host_attachment::retire_panic_contained(incident);
                    report_running_resident_stateless_build_retirement(
                        true,
                        "yielding tail holder refusal",
                    );
                }
                return Err(failure);
            }
        };
        let mut pending = Some(pending);
        let outcome = self.resident.with_running_root_inventory(
            self.task,
            x_extent,
            y_extent,
            root_plan,
            |term_lease, inventory| {
                let mut retained_zero_roots = None;
                let prepared = self.heap_scope.prepare_term_tail_build_with_inventory(
                    term_lease,
                    pending
                        .take()
                        .expect("one yielding tail miss retains its receipt"),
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
                                "yielding tail inventory refusal",
                            );
                        }
                        return Err(if inventory_refused {
                            dreamvm_error::YieldingResumeFailure::RootInventory
                        } else {
                            dreamvm_error::YieldingResumeFailure::Build
                        });
                    }
                };
                let commit = prepared
                    .build()
                    .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
                let (built, _objects, _words, retirement_incident) = commit.into_parts();
                drop(retained_zero_roots);
                report_running_resident_stateless_build_retirement(
                    retirement_incident,
                    "yielding tail inventory",
                );
                Ok(built)
            },
        );
        if let Some(pending) = pending
            && let Some(incident) = retire_selected_send_values(pending)
        {
            crate::host_attachment::retire_panic_contained(incident);
            report_running_resident_stateless_build_retirement(true, "yielding tail outer refusal");
        }
        outcome.map_err(|_| dreamvm_error::YieldingResumeFailure::RootInventory)?
    }

    fn build_plan_with_lexical_yielding_map_refresh(
        &mut self,
        plan: PreparedTermBuildPlan,
        snapshot: &dreamvm_interp::PreparedYieldingMapSnapshotStep,
    ) -> Result<dreamvm_gc::ProcessBuiltTerm, dreamvm_error::YieldingResumeFailure> {
        use dreamvm_gc::ProcessRegionTermBuildPreparationFailure as PreparationFailure;

        let lexical_authority = self
            .task
            .interp
            .current_dispatch_literal_semantic_authority()
            .ok_or(dreamvm_error::YieldingResumeFailure::Projection)?;
        let pins = match self
            .task
            .interp
            .pin_resident_yielding_map_snapshot_inputs(self.heap_scope, snapshot)
        {
            Ok(pins) => pins,
            Err(failure) => {
                if let Some(incident) = retire_selected_send_values(plan) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return Err(failure);
            }
        };
        let lease = self.resident.context.state.term_domain_lease();
        let atom_table = self.resident.context.state.atom_table();
        let pending = match self
            .heap_scope
            .try_term_tail_build(lease, plan, pins, |atom: erly_symbols::Atom| {
                atom_table.intern(atom.as_str())
            })
            .map_err(|failure| {
                if let Some(incident) = retire_selected_send_values(failure) {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                dreamvm_error::YieldingResumeFailure::Build
            })? {
            dreamvm_gc::ProcessRegionTermTailBuildAttempt::Appended(built) => return Ok(built),
            dreamvm_gc::ProcessRegionTermTailBuildAttempt::NeedsInventory(pending) => pending,
        };
        let mut pending = Some(pending);
        let (x_extent, y_extent) = self.task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(
            self.resident.process(),
            &self.task.interp,
            x_extent,
            y_extent,
            self.task.parked_apply_task(),
        );
        let outcome = lexical_authority
            .consume(|capability| {
                self.resident.with_running_root_inventory(
                    self.task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        let mut retained_zero_roots = None;
                        let mut post_rewrite = None;
                        let prepared = self.heap_scope.prepare_term_tail_build_with_inventory(
                            term_lease,
                            pending
                                .take()
                                .expect("one snapshot tail miss retains its receipt"),
                            |admission| {
                                let inventory = inventory.admit(admission)?;
                                let (roots, zero_roots, refresh) =
                                    inventory.into_process_region_collection_parts();
                                retained_zero_roots = Some(zero_roots);
                                post_rewrite = Some(refresh);
                                Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                            },
                        );
                        let prepared = match prepared {
                            Ok(prepared) => prepared,
                            Err(failure) => {
                                let inventory_refused =
                                    matches!(&failure.1,
                                    dreamvm_gc::ProcessRegionTermTailInventoryFailure::Preparation(
                                        PreparationFailure::Inventory(_)));
                                if let Some(incident) = retire_selected_send_values(failure) {
                                    crate::host_attachment::retire_panic_contained(incident);
                                }
                                return Err(if inventory_refused {
                                    dreamvm_error::YieldingResumeFailure::RootInventory
                                } else {
                                    dreamvm_error::YieldingResumeFailure::Build
                                });
                            }
                        };
                        let retained_zero_roots = retained_zero_roots
                            .ok_or(dreamvm_error::YieldingResumeFailure::RootInventory)?;
                        let post_rewrite = post_rewrite
                            .ok_or(dreamvm_error::YieldingResumeFailure::RootInventory)?;
                        let commit = prepared
                            .build_with_lexical_yielding_map_refresh(post_rewrite, &capability)
                            .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
                        let (built, _objects, _words, _retirement_incident) = commit.into_parts();
                        drop(retained_zero_roots);
                        Ok(built)
                    },
                )
            })
            .map_err(|_| dreamvm_error::YieldingResumeFailure::RootInventory);
        if let Some(pending) = pending
            && let Some(incident) = retire_selected_send_values(pending)
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
        outcome?
    }

    fn install_exception_plan(
        &mut self,
        plan: PreparedTermBuildPlan,
        local_roots: &[dreamvm_error::YieldingRootId],
        metadata: dreamvm_error::ResidentExceptionInstallMetadata,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let built = self.build_plan(plan, local_roots)?;
        let owner_nil = self.heap_scope.nil();
        let mut installed = [owner_nil; dreamvm_error::RESIDENT_EXCEPTION_TERM_CAPACITY];
        let term_count = metadata.term_count();
        let _literal_area_admissions = self
            .heap_scope
            .unpack_built_tuple_into_slice(built, &mut installed[..term_count])
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        let exception = metadata.finish_installed(installed, owner_nil);
        self.task.interp.install_resident_exception(exception);
        Ok(())
    }

    fn install_bif_exception(
        &mut self,
        reason: &'static str,
        reason_code: u8,
        cause: Option<&'static str>,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        let Some((bif, argument_roots)) = self.task.interp.resident_yielding_bif_origin() else {
            return Ok(false);
        };
        let mut arguments = Vec::new();
        arguments
            .try_reserve_exact(argument_roots.len())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        arguments.extend_from_slice(argument_roots);
        let entry = self
            .task
            .interp
            .bif_table
            .as_deref()
            .and_then(|table| table.entry_view(bif))
            .ok_or(dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
        if usize::try_from(entry.arity).ok() != Some(arguments.len()) {
            return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
        }
        let error_info_module =
            dreamvm_interp::bif_format_module(entry.module).unwrap_or("erl_erts_errors");
        let module = erly_symbols::Atom::from_utf8(entry.module.as_bytes())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        let function = erly_symbols::Atom::from_utf8(entry.function.as_bytes())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        let arity = arguments.len();
        let plan = PreparedTermBuildPlan::build(arity, move |builder, roots| {
            let mut args = builder.nil()?;
            for ordinal in (0..arity).rev() {
                let argument = selected_existing_build_root(builder, roots, ordinal)?;
                args = builder.cons(argument, args)?;
            }
            let reason = builder.atom(erly_symbols::Atom::known(reason))?;
            let module = builder.atom(module)?;
            let function = builder.atom(function)?;
            let error_module = builder.atom(erly_symbols::Atom::known(error_info_module))?;
            let error_info = if let Some(cause) = cause {
                let cause = builder.atom(erly_symbols::Atom::known(cause))?;
                builder.ordered_atom_map(&[
                    (erly_symbols::Atom::known("cause"), cause),
                    (erly_symbols::Atom::known("module"), error_module),
                ])?
            } else {
                let key = builder.atom(erly_symbols::Atom::known("module"))?;
                builder.singleton_map(key, error_module)?
            };
            let roles = builder.tuple(&[reason, module, function, args, error_info])?;
            builder.select_result(roles)
        })
        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        self.install_exception_plan(
            plan,
            &arguments,
            dreamvm_error::ResidentExceptionInstallMetadata::bif_error_with_synthetic_frame(
                reason_code,
            ),
        )?;
        Ok(true)
    }

    fn install_trace_session_badarg(&mut self) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        if self.task.interp.publish_resident_yielding_guard_failure()? {
            return Ok(());
        }
        if self.install_bif_exception("badarg", 3, Some("session"))? {
            return Ok(());
        }
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            debug_assert!(roots.is_empty());
            let reason = builder.atom(erly_symbols::Atom::known("badarg"))?;
            let cause = builder.atom(erly_symbols::Atom::known("session"))?;
            let module = builder.atom(erly_symbols::Atom::known("erl_erts_errors"))?;
            let error_info = builder.ordered_atom_map(&[
                (erly_symbols::Atom::known("cause"), cause),
                (erly_symbols::Atom::known("module"), module),
            ])?;
            let roles = builder.tuple(&[reason, error_info])?;
            builder.select_result(roles)
        })
        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        self.install_exception_plan(
            plan,
            &[],
            dreamvm_error::ResidentExceptionInstallMetadata::yielding_badopt(),
        )
    }
}

#[cfg(feature = "beam")]
pub(crate) fn drive_running_yielding_semantic_pair(
    task: &mut crate::Task,
    resident: &mut ActiveBeamKernelResidentScope<'_>,
    access: &mut RunningYieldingSemanticPairAccess<'_, '_, '_>,
    left: dreamvm_error::YieldingRootId,
    right: dreamvm_error::YieldingRootId,
    purpose: dreamvm_error::YieldingSemanticPurpose,
    work_budget: u32,
) -> Result<dreamvm_error::YieldingSemanticStep, dreamvm_error::YieldingResumeFailure> {
    use dreamvm_term::PreparedMapUpdateCandidateSemanticProgress as Progress;

    let slice_limit = usize::try_from(work_budget.max(1)).unwrap_or(1).min(64);
    let mut cumulative_reductions = 0usize;
    let pending = |reductions: usize| {
        Ok(dreamvm_error::YieldingSemanticStep::Pending {
            reductions: u32::try_from(reductions).unwrap_or(u32::MAX).max(1),
        })
    };
    loop {
        let remaining = slice_limit.saturating_sub(cumulative_reductions);
        if remaining == 0 {
            return pending(cumulative_reductions);
        }
        let (progress, root_bank_reductions) =
            access.advance(task, resident, left, right, purpose, remaining)?;
        let work_receipt = |work_charged: usize| root_bank_reductions.unwrap_or(work_charged);
        let step_receipt = |work_charged: usize| work_receipt(work_charged).max(1);
        match progress {
            Progress::Pending { work_charged } => {
                return pending(cumulative_reductions.saturating_add(step_receipt(work_charged)));
            }
            Progress::NeedHashCapacity { work_charged, .. } => {
                if purpose != dreamvm_error::YieldingSemanticPurpose::ExactHash {
                    return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
                }
                match task.interp.reserve_resident_yielding_semantic_pair(
                    dreamvm_interp::YieldingSemanticPairReservation::Hash,
                ) {
                    Ok(()) | Err(dreamvm_error::YieldingResumeFailure::Allocation) => {
                        return pending(
                            cumulative_reductions.saturating_add(step_receipt(work_charged)),
                        );
                    }
                    Err(failure) => return Err(failure),
                }
            }
            Progress::ReadyHash { work_charged, hash } => {
                if purpose != dreamvm_error::YieldingSemanticPurpose::ExactHash {
                    return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
                }
                task.interp.finish_resident_yielding_semantic_pair()?;
                return Ok(dreamvm_error::YieldingSemanticStep::Ready {
                    result: dreamvm_error::YieldingSemanticResult::Hash(hash),
                    reductions: u32::try_from(
                        cumulative_reductions.saturating_add(work_receipt(work_charged)),
                    )
                    .unwrap_or(u32::MAX),
                });
            }
            Progress::NeedPairCapacity { work_charged, .. } => {
                match task.interp.reserve_resident_yielding_semantic_pair(
                    dreamvm_interp::YieldingSemanticPairReservation::Pair,
                ) {
                    Ok(()) | Err(dreamvm_error::YieldingResumeFailure::Allocation) => {
                        return pending(
                            cumulative_reductions.saturating_add(step_receipt(work_charged)),
                        );
                    }
                    Err(failure) => return Err(failure),
                }
            }
            Progress::NeedResidentIdentityCapacity { work_charged } => {
                match task.interp.reserve_resident_yielding_semantic_pair(
                    dreamvm_interp::YieldingSemanticPairReservation::ResidentIdentity,
                ) {
                    Ok(()) | Err(dreamvm_error::YieldingResumeFailure::Allocation) => {
                        return pending(
                            cumulative_reductions.saturating_add(step_receipt(work_charged)),
                        );
                    }
                    Err(failure) => return Err(failure),
                }
            }
            Progress::NeedMapScheduleCapacity { work_charged } => {
                match task.interp.reserve_resident_yielding_semantic_pair(
                    dreamvm_interp::YieldingSemanticPairReservation::Schedule,
                ) {
                    Ok(()) | Err(dreamvm_error::YieldingResumeFailure::Allocation) => {
                        return pending(
                            cumulative_reductions.saturating_add(step_receipt(work_charged)),
                        );
                    }
                    Err(failure) => return Err(failure),
                }
            }
            Progress::NeedResidentSemanticRoot { work_charged, need } => {
                if root_bank_reductions.is_some() {
                    return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
                }
                let mut admission = task
                    .interp
                    .prepare_resident_yielding_semantic_pair_root(need)?;
                let term_lease = resident.context.state.term_domain_lease();
                let fulfilled = task.interp.with_resident_yielding_semantic_pair_root_slots(
                    &mut admission,
                    |generation, source_role, need, source, target| {
                        access.fulfill(term_lease, source, generation, source_role, need, target)
                    },
                );
                match fulfilled {
                    Ok(Ok(())) => task
                        .interp
                        .finish_resident_yielding_semantic_pair_root(admission)?,
                    Ok(Err(RunningYieldingSemanticPairRootFailure::Allocation)) => {
                        task.interp
                            .cancel_resident_yielding_semantic_pair_root(admission)?;
                        return pending(
                            cumulative_reductions.saturating_add(step_receipt(work_charged)),
                        );
                    }
                    Ok(Err(_)) | Err(_) => {
                        task.interp
                            .cancel_resident_yielding_semantic_pair_root(admission)?;
                        return Err(dreamvm_error::YieldingResumeFailure::RootInventory);
                    }
                }
                cumulative_reductions =
                    cumulative_reductions.saturating_add(step_receipt(work_charged));
                if cumulative_reductions >= slice_limit {
                    return pending(cumulative_reductions);
                }
                continue;
            }
            Progress::NeedResidentSemanticRootPair {
                work_charged,
                needs,
            } => {
                if root_bank_reductions.is_some() {
                    return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
                }
                let admission = task
                    .interp
                    .prepare_resident_yielding_semantic_pair_roots(needs)?;
                match admission {
                    dreamvm_interp::YieldingSemanticPairRootAdmissionOutcome::Single(
                        mut admission,
                    ) => {
                        let term_lease = resident.context.state.term_domain_lease();
                        let fulfilled =
                            task.interp.with_resident_yielding_semantic_pair_root_slots(
                                &mut admission,
                                |generation, source_role, need, source, target| {
                                    access.fulfill(
                                        term_lease,
                                        source,
                                        generation,
                                        source_role,
                                        need,
                                        target,
                                    )
                                },
                            );
                        match fulfilled {
                            Ok(Ok(())) => task
                                .interp
                                .finish_resident_yielding_semantic_pair_root(admission)?,
                            Ok(Err(RunningYieldingSemanticPairRootFailure::Allocation)) => {
                                task.interp
                                    .cancel_resident_yielding_semantic_pair_root(admission)?;
                                return pending(
                                    cumulative_reductions
                                        .saturating_add(step_receipt(work_charged)),
                                );
                            }
                            Ok(Err(_)) | Err(_) => {
                                task.interp
                                    .cancel_resident_yielding_semantic_pair_root(admission)?;
                                return Err(dreamvm_error::YieldingResumeFailure::RootInventory);
                            }
                        }
                        cumulative_reductions =
                            cumulative_reductions.saturating_add(step_receipt(work_charged));
                    }
                    dreamvm_interp::YieldingSemanticPairRootAdmissionOutcome::Pair(
                        mut admission,
                    ) => {
                        let term_lease = resident.context.state.term_domain_lease();
                        let mut attempted_resolutions = 0usize;
                        let fulfilled = task
                            .interp
                            .with_resident_yielding_semantic_pair_root_pair_slots(
                                &mut admission,
                                |generation, source_role, need, source, target| {
                                    attempted_resolutions = attempted_resolutions.saturating_add(1);
                                    access.fulfill(
                                        term_lease,
                                        source,
                                        generation,
                                        source_role,
                                        need,
                                        target,
                                    )
                                },
                            );
                        match fulfilled {
                            Ok(Ok(())) if attempted_resolutions == 2 => task
                                .interp
                                .finish_resident_yielding_semantic_pair_roots(admission)?,
                            Ok(Ok(())) => {
                                task.interp
                                    .cancel_resident_yielding_semantic_pair_roots(admission)?;
                                return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
                            }
                            Ok(Err(RunningYieldingSemanticPairRootFailure::Allocation)) => {
                                task.interp
                                    .cancel_resident_yielding_semantic_pair_roots(admission)?;
                                let receipts = step_receipt(work_charged)
                                    .saturating_add(attempted_resolutions.saturating_sub(1));
                                return pending(cumulative_reductions.saturating_add(receipts));
                            }
                            Ok(Err(_)) | Err(_) => {
                                task.interp
                                    .cancel_resident_yielding_semantic_pair_roots(admission)?;
                                return Err(dreamvm_error::YieldingResumeFailure::RootInventory);
                            }
                        }
                        cumulative_reductions = cumulative_reductions
                            .saturating_add(step_receipt(work_charged))
                            .saturating_add(1);
                    }
                }
                if cumulative_reductions >= slice_limit {
                    return pending(cumulative_reductions);
                }
                continue;
            }
            Progress::RetireDuplicateResidentRoot {
                work_charged,
                duplicate_role,
                canonical_role,
            } => {
                task.interp
                    .retire_resident_yielding_semantic_pair_duplicate_root(
                        duplicate_role,
                        canonical_role,
                    )?;
                cumulative_reductions =
                    cumulative_reductions.saturating_add(step_receipt(work_charged));
                if cumulative_reductions >= slice_limit {
                    return pending(cumulative_reductions);
                }
                continue;
            }
            Progress::Ready {
                work_charged,
                equal,
            } => {
                if !matches!(
                    purpose,
                    dreamvm_error::YieldingSemanticPurpose::ExactEquality
                ) {
                    return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
                }
                task.interp.finish_resident_yielding_semantic_pair()?;
                return Ok(dreamvm_error::YieldingSemanticStep::Ready {
                    result: dreamvm_error::YieldingSemanticResult::Equality(equal),
                    reductions: u32::try_from(
                        cumulative_reductions.saturating_add(work_receipt(work_charged)),
                    )
                    .unwrap_or(u32::MAX),
                });
            }
            Progress::ReadyOrder {
                work_charged,
                order,
            } => {
                if !matches!(
                    purpose,
                    dreamvm_error::YieldingSemanticPurpose::ArithmeticOrder
                        | dreamvm_error::YieldingSemanticPurpose::TotalOrder
                ) {
                    return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
                }
                task.interp.finish_resident_yielding_semantic_pair()?;
                return Ok(dreamvm_error::YieldingSemanticStep::Ready {
                    result: dreamvm_error::YieldingSemanticResult::Ordering(order),
                    reductions: u32::try_from(
                        cumulative_reductions.saturating_add(work_receipt(work_charged)),
                    )
                    .unwrap_or(u32::MAX),
                });
            }
            Progress::ReadyMembership { .. } | Progress::ReadyRoutedMembership { .. } => {
                return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
            }
        }
    }
}

#[cfg(feature = "beam")]
impl dreamvm_error::YieldingResumeDestination for RunningYieldingResumeDestination<'_, '_> {
    fn admit_trace_transaction(
        &mut self,
    ) -> Result<
        dreamvm_error::YieldingTracerModuleQualification,
        dreamvm_error::YieldingResumeFailure,
    > {
        use crate::selected_tracer_callback::SelectedTracerAdmissionProgress as Progress;
        use dreamvm_error::{
            YieldingResumeFailure as Failure, YieldingTracerModuleQualification as Answer,
        };
        if self
            .task
            .interp
            .resident_yielding_trace_admission()
            .is_some()
        {
            return Ok(Answer::Qualified);
        }
        let progress = crate::selected_tracer_callback::admit_selected_trace_transaction(
            &self.environment.code_server,
            &self.environment.bifs.bif_table,
            &self.environment.bifs.process_bif_table,
            self.resident.services.identity_domain(),
        )
        .map_err(|incident| {
            self.task.interp.retain_resident_code_mutation_retirement(
                dreamvm_interp::ResidentCodeMutationRetirement::Incident(incident),
            );
            Failure::BackendInvariant
        })?;
        match progress {
            Progress::Busy(retry) => {
                self.task
                    .interp
                    .retain_resident_yielding_trace_admission_retry(retry);
                Ok(Answer::Pending)
            }
            Progress::Rejected => Ok(Answer::Rejected),
            Progress::Admitted(admission) => {
                assert!(
                    self.task
                        .interp
                        .replace_resident_yielding_trace_admission(admission)
                        .is_none(),
                    "fresh trace transaction installs once"
                );
                Ok(Answer::Qualified)
            }
        }
    }

    fn qualify_tracer_module(
        &mut self,
        module: &erly_symbols::Atom,
    ) -> Result<
        dreamvm_error::YieldingTracerModuleQualification,
        dreamvm_error::YieldingResumeFailure,
    > {
        use dreamvm_error::{
            YieldingResumeFailure as Failure, YieldingTracerModuleQualification as Answer,
        };
        let admission = self
            .task
            .interp
            .resident_yielding_trace_admission()
            .ok_or(Failure::BackendInvariant)?;
        let builtin = module.as_str() == "erl_tracer";
        if (builtin && admission.module().is_none()) || admission.module() == Some(module) {
            return Ok(Answer::Qualified);
        }
        let qualified = match admission.qualify_old_module(module) {
            Ok(Some(qualified)) => qualified,
            Ok(None) => return Ok(Answer::Rejected),
            Err(_) => return Err(Failure::BackendInvariant),
        };
        if let Some(displaced) = self
            .task
            .interp
            .replace_resident_yielding_trace_admission(qualified)
        {
            self.task.interp.retain_resident_code_mutation_retirement(
                dreamvm_interp::ResidentCodeMutationRetirement::TraceAdmission(displaced),
            );
        }
        // Resume the same parser head after retiring this displaced cohort.
        // A slice cannot accumulate another displacement under its guards.
        Ok(Answer::Pending)
    }

    #[allow(
        clippy::type_complexity,
        reason = "the registry commit borrows only its once-only prepared return action"
    )]
    fn settle_trace_session_create(
        &mut self,
        plan: PreparedTermBuildPlan,
        publication: &mut dyn FnMut(
            &mut dyn FnMut() -> Result<(), dreamvm_error::YieldingResumeFailure>,
        ) -> Result<(), dreamvm_error::YieldingResumeFailure>,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::{YieldingBuildTarget, YieldingResumeFailure as Failure};
        let admission = self
            .task
            .interp
            .resident_yielding_trace_admission()
            .ok_or(Failure::BackendInvariant)?;
        let target = self
            .task
            .interp
            .prepare_resident_yielding_build_target(YieldingBuildTarget::Return)?;
        let built = self.build_plan(plan, &[])?;
        let mut built = Some(built);
        let mut target = Some(target);
        let mut called = false;
        let mut result = None;
        let domain = self.resident.services.identity_domain().clone();
        let qualified = admission.with_publication_permission(&domain, &mut || {
            let mut publish_return = || {
                assert!(
                    !called,
                    "session creation publishes its prepared return once"
                );
                called = true;
                self.task
                    .interp
                    .resident_yielding_build_result_partition(
                        target.take().expect("one prepared session target"),
                    )
                    .publish(built.take().expect("one prepared session return"));
                Ok(())
            };
            result = Some(publication(&mut publish_return));
        });
        match qualified {
            Err(incident) => {
                self.task.interp.retain_resident_code_mutation_retirement(
                    dreamvm_interp::ResidentCodeMutationRetirement::Incident(incident),
                );
                Err(Failure::BackendInvariant)
            }
            Ok(Err(_)) => Err(Failure::TraceProgramGeneration),
            Ok(Ok(())) => {
                let result = result.expect("qualified session publication runs once");
                assert!(
                    result.is_ok() == called,
                    "session publication commits the registry exactly after its prepared return"
                );
                result
            }
        }
    }

    fn settle_trace4(
        &mut self,
        request: &dreamvm_error::YieldingTrace4Request,
    ) -> Result<dreamvm_error::YieldingTrace4Settlement, dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::{
            SelectedTraceChangeOutcome as Outcome, YieldingBuildTarget, YieldingResumeFailure,
            YieldingTrace4Purpose, YieldingTrace4Settlement,
        };
        if matches!(
            request.target,
            dreamvm_error::YieldingTraceTarget::NewProcesses { .. }
                | dreamvm_error::YieldingTraceTarget::NewPorts
        ) {
            use dreamvm_trace::registry::{
                SelectedTraceDestination as Destination, SelectedTraceeAssociation as Association,
                SelectedTraceePublication as Publication,
                SelectedTraceePublicationRejection as Rejection,
            };
            if !matches!(request.purpose, YieldingTrace4Purpose::Ordinary) {
                return Err(YieldingResumeFailure::BackendInvariant);
            }
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let zero = builder.small(0)?;
                builder.select_result(zero)
            })
            .map_err(|_| YieldingResumeFailure::Build)?;
            let vm = self
                .resident
                .vm_registries
                .ok_or(YieldingResumeFailure::BackendInvariant)?;
            let admission = self
                .task
                .interp
                .resident_yielding_trace_admission()
                .ok_or(YieldingResumeFailure::BackendInvariant)?;
            let target = self
                .task
                .interp
                .prepare_resident_yielding_build_target(YieldingBuildTarget::Return)?;
            let built = self.build_plan(plan, &[])?;
            let mut target = Some(target);
            let mut built = Some(built);
            let mut displaced = None;
            let mut displaced_ports = None;
            let mut sessions = vm.trace_write();
            let reservation = match sessions.reserve_selected_tracee(request.session_id, 0) {
                Ok(reservation) => reservation,
                Err(Rejection::Allocation) => return Err(YieldingResumeFailure::Allocation),
                Err(Rejection::MissingSession) => {
                    drop(sessions);
                    self.install_trace_session_badarg()?;
                    return Ok(YieldingTrace4Settlement::Raised);
                }
                Err(Rejection::IdentityExhausted) => {
                    return Err(YieldingResumeFailure::BackendInvariant);
                }
            };
            let affects_ports =
                matches!(request.target, dreamvm_error::YieldingTraceTarget::NewPorts)
                    || matches!(
                        request.target,
                        dreamvm_error::YieldingTraceTarget::NewProcesses {
                            include_ports: true
                        }
                    );
            let affects_processes = matches!(
                request.target,
                dreamvm_error::YieldingTraceTarget::NewProcesses { .. }
            );

            // erl_trace.c::erts_change_new_p_tracing always replaces the
            // default tracer, including on disable. A nil tracer clears all
            // remaining tracee flags in get_new_p_tracing.
            let association = match &request.destination {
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
                None if request.enable => sessions
                    .selected_session_handle(request.session_id)
                    .map(|handle| Association::Session(Arc::downgrade(&handle))),
                None => None,
            };

            let mask_processes = if affects_processes {
                request.flags & dreamvm_trace::flags::PROCESS_TRACEE_FLAGS
            } else {
                0
            };
            let old_processes = if affects_processes {
                sessions.selected_new_process_trace(request.session_id)
            } else {
                None
            };
            let flags_processes = if request.enable {
                old_processes.map_or(0, |(flags, _)| *flags) | mask_processes
            } else {
                old_processes.map_or(0, |(flags, _)| *flags) & !mask_processes
            };
            let flags_processes = if association.is_some() {
                flags_processes
            } else {
                0
            };
            let mut publication_processes = if affects_processes {
                Some(if flags_processes == 0 {
                    Publication::Remove
                } else {
                    Publication::Set {
                        flags: flags_processes,
                        association: association
                            .clone()
                            .ok_or(YieldingResumeFailure::BackendInvariant)?,
                    }
                })
            } else {
                None
            };

            let mask_ports = if affects_ports {
                request.flags & dreamvm_trace::flags::PORT_TRACEE_FLAGS
            } else {
                0
            };
            let old_ports = if affects_ports {
                sessions.selected_new_port_trace(request.session_id)
            } else {
                None
            };
            let flags_ports = if request.enable {
                old_ports.map_or(0, |(flags, _)| *flags) | mask_ports
            } else {
                old_ports.map_or(0, |(flags, _)| *flags) & !mask_ports
            };
            let flags_ports = if association.is_some() {
                flags_ports
            } else {
                0
            };
            let mut publication_ports = if affects_ports {
                Some(if flags_ports == 0 {
                    Publication::Remove
                } else {
                    Publication::Set {
                        flags: flags_ports,
                        association: association.ok_or(YieldingResumeFailure::BackendInvariant)?,
                    }
                })
            } else {
                None
            };

            let domain = self.resident.services.identity_domain().clone();
            let result = admission.with_publication_permission(&domain, &mut || {
                self.task
                    .interp
                    .resident_yielding_build_result_partition(
                        target.take().expect("one future-process target"),
                    )
                    .publish(built.take().expect("one future-process scalar return"));
                if mask_processes != 0
                    && let Some(source) = publication_processes.take()
                {
                    displaced = Some(
                        sessions
                            .publish_selected_new_process_trace(&reservation, source)
                            .unwrap_or_else(|_| {
                                panic!("reserved session remains locked through publication")
                            }),
                    );
                }
                if mask_ports != 0
                    && let Some(source) = publication_ports.take()
                {
                    displaced_ports = Some(
                        sessions
                            .publish_selected_new_port_trace(&reservation, source)
                            .unwrap_or_else(|_| {
                                panic!("reserved session remains locked through publication")
                            }),
                    );
                }
            });
            drop(sessions);
            let mut first = None;
            let result = match result {
                Err(incident) => {
                    first = Some(incident);
                    Err(YieldingResumeFailure::BackendInvariant)
                }
                Ok(Err(_)) => Err(YieldingResumeFailure::TraceProgramGeneration),
                Ok(Ok(())) => Ok(()),
            };
            // Original request state remains rooted through refusal. Each
            // detached source retires independently after the registry loan;
            // arbitrary module-state destructors cannot skip the suffix.
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(reservation))),
                &mut first,
            );
            retain_first_panic(
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    drop(publication_processes)
                })),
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
            if let Some(incident) = first {
                self.task.interp.retain_resident_code_mutation_retirement(
                    dreamvm_interp::ResidentCodeMutationRetirement::Incident(incident),
                );
            }
            result?;
            return Ok(YieldingTrace4Settlement::Returned);
        }
        if matches!(
            request.target,
            dreamvm_error::YieldingTraceTarget::Processes { .. }
                | dreamvm_error::YieldingTraceTarget::Ports { .. }
                | dreamvm_error::YieldingTraceTarget::All { .. }
                | dreamvm_error::YieldingTraceTarget::DisableAllProcesses
                | dreamvm_error::YieldingTraceTarget::DisableAll
        ) {
            if (!matches!(
                request.target,
                dreamvm_error::YieldingTraceTarget::Processes { .. }
                    | dreamvm_error::YieldingTraceTarget::Ports { .. }
                    | dreamvm_error::YieldingTraceTarget::All { .. }
            ) && request.enable)
                || !matches!(request.purpose, YieldingTrace4Purpose::Ordinary)
            {
                self.install_badarg()?;
                return Ok(YieldingTrace4Settlement::Raised);
            }
            if !self.task.interp.has_resident_yielding_trace_change() {
                let target = self
                    .task
                    .interp
                    .prepare_resident_yielding_build_target(YieldingBuildTarget::Return)?;
                let returned = self.task.interp.retain_resident_yielding_nil_root()?;
                let reservation = match self.environment.trace_lifecycle.try_reserve() {
                    Ok(reservation) => reservation,
                    Err(dreamvm_resources::trace_lifecycle::TraceLifecycleRefusal::Busy) => {
                        self.task.interp.release_resident_yielding_root(returned)?;
                        return Ok(YieldingTrace4Settlement::Pending);
                    }
                    Err(_) => {
                        self.task.interp.release_resident_yielding_root(returned)?;
                        return Err(YieldingResumeFailure::BackendInvariant);
                    }
                };
                let operation = if matches!(
                    request.target,
                    dreamvm_error::YieldingTraceTarget::Processes { .. }
                        | dreamvm_error::YieldingTraceTarget::Ports { .. }
                        | dreamvm_error::YieldingTraceTarget::All { .. }
                ) {
                    let session = self.resident.vm_registries.and_then(|vm| {
                        vm.trace
                            .read()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .selected_session_handle(request.session_id)
                    });
                    if session.is_none()
                        && request.session_id != dreamvm_trace::registry::SESSION_DEFAULT
                    {
                        self.task.interp.release_resident_yielding_root(returned)?;
                        drop(reservation);
                        self.install_trace_session_badarg()?;
                        return Ok(YieldingTrace4Settlement::Raised);
                    }
                    Some(Arc::new(
                        dreamvm_resources::trace_lifecycle::TraceLifecycleProcessOperation {
                            request: request.clone(),
                            session,
                            admission: self
                                .task
                                .interp
                                .resident_yielding_trace_admission()
                                .ok_or(YieldingResumeFailure::BackendInvariant)?,
                        },
                    ))
                } else {
                    None
                };
                let configured = match operation.as_ref() {
                    Some(operation) => reservation.prepare_process_domain(operation),
                    None => reservation.prepare_disable_all(request.session_id, request.flags),
                };
                if !configured {
                    self.task.interp.release_resident_yielding_root(returned)?;
                    return Err(YieldingResumeFailure::BackendInvariant);
                }
                self.task
                    .interp
                    .prepare_resident_yielding_trace_process_domain(
                        reservation,
                        target,
                        returned,
                        matches!(
                            request.target,
                            dreamvm_error::YieldingTraceTarget::DisableAll
                        ),
                        operation,
                    )?;
                return Ok(YieldingTrace4Settlement::Pending);
            }
            let Some(count) = self
                .task
                .interp
                .step_resident_yielding_trace_process_domain()?
            else {
                return Ok(YieldingTrace4Settlement::Pending);
            };
            let count =
                i64::try_from(count).map_err(|_| YieldingResumeFailure::BackendInvariant)?;
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let count = builder.small(count)?;
                builder.select_result(count)
            })
            .map_err(|_| YieldingResumeFailure::Build)?;
            let built = self.build_plan(plan, &[])?;
            self.task
                .interp
                .finish_resident_trace_process_domain(built)?;
            return Ok(YieldingTrace4Settlement::Returned);
        }
        if !self.task.interp.has_resident_yielding_trace_change() {
            let tracee = match &request.target {
                dreamvm_error::YieldingTraceTarget::Processes { .. }
                | dreamvm_error::YieldingTraceTarget::Ports { .. }
                | dreamvm_error::YieldingTraceTarget::All { .. }
                | dreamvm_error::YieldingTraceTarget::NewProcesses { .. }
                | dreamvm_error::YieldingTraceTarget::NewPorts
                | dreamvm_error::YieldingTraceTarget::DisableAllProcesses
                | dreamvm_error::YieldingTraceTarget::DisableAll => {
                    unreachable!("process-domain branch precedes target resolution")
                }
                dreamvm_error::YieldingTraceTarget::Process(pid) => pid.clone(),
                dreamvm_error::YieldingTraceTarget::Port(port) => {
                    if port
                        .local_parts(self.resident.services.identity_domain())
                        .is_none()
                    {
                        self.install_badarg()?;
                        return Ok(YieldingTrace4Settlement::Raised);
                    }
                    self.resident.process().pid.clone()
                }
                dreamvm_error::YieldingTraceTarget::Registered(name) => {
                    let name = self
                        .resident
                        .context
                        .state
                        .atom_table()
                        .existing(name.as_str());
                    let resolved = name.as_ref().and_then(|name| {
                        match self.resident.services().whereis_name(name) {
                            Some(dreamvm_process::RegName::Pid(pid)) => {
                                self.resident.services().canonical_local_pid(&pid)
                            }
                            Some(dreamvm_process::RegName::Port(_)) | None => None,
                        }
                    });
                    let Some(pid) = resolved else {
                        self.install_badarg()?;
                        return Ok(YieldingTrace4Settlement::Raised);
                    };
                    pid
                }
            };
            // Build and admit the scalar terminal before taking either the trace
            // registry or target-process lock. The final publication below only
            // writes a previously built word into an admitted destination.
            let target = self
                .task
                .interp
                .prepare_resident_yielding_build_target(YieldingBuildTarget::Return)?;
            let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
                debug_assert!(roots.is_empty());
                let value = match request.purpose {
                    YieldingTrace4Purpose::Ordinary => builder.small(1)?,
                    YieldingTrace4Purpose::MatchAction { .. } => {
                        builder.atom(erly_symbols::Atom::known("true"))?
                    }
                };
                builder.select_result(value)
            })
            .map_err(|_| YieldingResumeFailure::Build)?;
            let built = self.build_plan(plan, &[])?;
            // Both boolean alternatives are immediate atoms and carry no movable
            // result root. Prepare them before the registry lock; selection and
            // terminal publication below cannot allocate or retire resources.
            let built_false = if matches!(
                request.purpose,
                YieldingTrace4Purpose::MatchAction {
                    return_changed: true,
                    ..
                }
            ) {
                let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                    let value = builder.atom(erly_symbols::Atom::known("false"))?;
                    builder.select_result(value)
                })
                .map_err(|_| YieldingResumeFailure::Build)?;
                Some(self.build_plan(plan, &[])?)
            } else {
                None
            };
            let vm = self
                .resident
                .vm_registries
                .ok_or(YieldingResumeFailure::BackendInvariant)?;
            let session = {
                let sessions = vm
                    .trace
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                sessions.selected_session_handle(request.session_id)
            };
            if session.is_none() && request.session_id != dreamvm_trace::registry::SESSION_DEFAULT {
                self.install_trace_session_badarg()?;
                return Ok(YieldingTrace4Settlement::Raised);
            }

            self.task.interp.prepare_resident_yielding_trace_change(
                tracee,
                request.clone(),
                session,
                target,
                (built, built_false),
            )?;
        }
        let outcome = self
            .resident
            .with_resident_ops(self.heap_scope, |residents| {
                self.task
                    .interp
                    .step_resident_yielding_trace_change(residents)
            });
        let outcome = match outcome {
            Ok(Some(outcome)) => outcome,
            Ok(None) => return Ok(YieldingTrace4Settlement::Pending),
            Err(incident) => {
                crate::host_attachment::retire_panic_contained(incident);
                return Err(YieldingResumeFailure::BackendInvariant);
            }
        };
        match outcome {
            Outcome::Applied { changed } => {
                self.task
                    .interp
                    .finish_resident_yielding_trace_change(changed);
                let flags = self.resident.process().flags.effective_trace_flags();
                self.task.interp.refresh_selected_current_trace_flags(flags);
                Ok(YieldingTrace4Settlement::Returned)
            }
            Outcome::TargetGone | Outcome::Badarg => {
                self.install_badarg()?;
                Ok(YieldingTrace4Settlement::Raised)
            }
            Outcome::MissingSession => {
                self.install_trace_session_badarg()?;
                Ok(YieldingTrace4Settlement::Raised)
            }
            Outcome::StaleGeneration => Err(YieldingResumeFailure::TraceProgramGeneration),
            Outcome::Allocation => Err(YieldingResumeFailure::Allocation),
            Outcome::Retired => Err(YieldingResumeFailure::BackendInvariant),
        }
    }

    fn pop_list_root(
        &mut self,
        source: dreamvm_error::YieldingRootId,
    ) -> Result<dreamvm_error::YieldingListCell, dreamvm_error::YieldingResumeFailure> {
        let result = self
            .task
            .interp
            .pop_resident_yielding_list_root(self.heap_scope, source);
        #[cfg(all(test, feature = "beam"))]
        subtract_root_tests::observe_pop(self, source, &result);
        result
    }

    fn drain_byte_list_prefix(
        &mut self,
        list_root: dreamvm_error::YieldingRootId,
        buf: &mut [u8],
    ) -> Result<usize, dreamvm_error::YieldingResumeFailure> {
        #[cfg(all(test, feature = "beam"))]
        if subtract_root_tests::targets_subtract(self) {
            return Ok(0);
        }
        self.task
            .interp
            .drain_resident_yielding_byte_list_prefix(self.heap_scope, list_root, buf)
    }

    fn tuple_arity(
        &mut self,
        tuple: dreamvm_error::YieldingRootId,
    ) -> Result<Option<usize>, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_tuple_arity(self.heap_scope, tuple)
    }

    fn retain_tuple_element(
        &mut self,
        tuple: dreamvm_error::YieldingRootId,
        index: usize,
    ) -> Result<dreamvm_error::YieldingRootId, dreamvm_error::YieldingResumeFailure> {
        #[cfg(all(test, feature = "beam", feature = "test-observability"))]
        if fenced_encode_tests::refuse_option_root(self) {
            return Err(dreamvm_error::YieldingResumeFailure::Allocation);
        }
        self.task
            .interp
            .retain_resident_yielding_tuple_element(self.heap_scope, tuple, index)
    }

    fn retain_root(
        &mut self,
        source: dreamvm_error::YieldingRootId,
    ) -> Result<dreamvm_error::YieldingRootId, dreamvm_error::YieldingResumeFailure> {
        self.task.interp.retain_resident_yielding_root(source)
    }

    fn release_root(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        #[cfg(all(test, feature = "beam"))]
        let before = subtract_root_tests::before_release(self, root);
        let result = self.task.interp.release_resident_yielding_root(root);
        #[cfg(all(test, feature = "beam"))]
        subtract_root_tests::observe_release(self, root, before, &result);
        result
    }

    fn roots_equal(
        &mut self,
        left: dreamvm_error::YieldingRootId,
        right: dreamvm_error::YieldingRootId,
        relation: dreamvm_error::YieldingEquality,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        #[cfg(test)]
        yielding_slice_tests::observe_iterator_equality(self);
        self.task
            .interp
            .resident_yielding_roots_equal(self.heap_scope, left, right, relation)
    }

    fn roots_total_cmp(
        &mut self,
        left: dreamvm_error::YieldingRootId,
        right: dreamvm_error::YieldingRootId,
    ) -> Result<core::cmp::Ordering, dreamvm_error::YieldingResumeFailure> {
        #[cfg(all(test, feature = "beam"))]
        yielding_slice_tests::observe_printer_order(self)?;
        self.task
            .interp
            .resident_yielding_roots_total_cmp(self.heap_scope, left, right)
    }

    fn advance_semantic_pair(
        &mut self,
        left: dreamvm_error::YieldingRootId,
        right: dreamvm_error::YieldingRootId,
        purpose: dreamvm_error::YieldingSemanticPurpose,
        work_budget: u32,
    ) -> Result<dreamvm_error::YieldingSemanticStep, dreamvm_error::YieldingResumeFailure> {
        #[cfg(all(test, feature = "beam"))]
        yielding_slice_tests::observe_printer_semantic_pair(self);
        let heap_scope = &mut *self.heap_scope;
        if let Some(step) = self
            .task
            .interp
            .try_immediate_scalar_semantic_step(heap_scope, left, right, purpose)?
        {
            return Ok(step);
        }
        let task = &mut *self.task;
        let resident = &mut *self.resident;
        if purpose == dreamvm_error::YieldingSemanticPurpose::ExactHash {
            let mut access = RunningYieldingSemanticPairAccess::ExactHash(heap_scope);
            drive_running_yielding_semantic_pair(
                task,
                resident,
                &mut access,
                left,
                right,
                purpose,
                work_budget,
            )
        } else {
            let term_context = dreamvm_process::ProcessTermContext::new(heap_scope);
            term_context.with_yielding_semantic_pair_loan(|loan| {
                let mut access = RunningYieldingSemanticPairAccess::Comparison(loan);
                drive_running_yielding_semantic_pair(
                    task,
                    resident,
                    &mut access,
                    left,
                    right,
                    purpose,
                    work_budget,
                )
            })
        }
    }

    fn portable_hash_range(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<u64>, dreamvm_error::YieldingResumeFailure> {
        let terms = dreamvm_process::ProcessTermContext::new(self.heap_scope);
        self.task
            .interp
            .resident_yielding_portable_hash_range(&terms, root)
    }

    fn advance_portable_hash(
        &mut self,
        source: dreamvm_error::YieldingRootId,
        algorithm: dreamvm_error::YieldingPortableHashAlgorithm,
        work_budget: u32,
    ) -> Result<dreamvm_error::YieldingPortableHashStep, dreamvm_error::YieldingResumeFailure> {
        use dreamvm_interp::ResidentYieldingPortableHashAdvance as Advance;
        use dreamvm_term::RegionSetPortableHashProgress as Progress;

        let work = |work_charged: usize| u32::try_from(work_charged).unwrap_or(u32::MAX);
        let pending = |work_charged: usize| {
            Ok(dreamvm_error::YieldingPortableHashStep::Pending {
                work: work(work_charged),
            })
        };
        let progress = {
            let terms = dreamvm_process::ProcessTermContext::new(self.heap_scope);
            let lease = self.resident.context.state.term_domain_lease();
            self.task
                .interp
                .start_or_resume_resident_yielding_portable_hash(
                    &terms,
                    lease,
                    source,
                    algorithm,
                    usize::try_from(work_budget.max(1)).unwrap_or(1),
                )?
        };
        match progress {
            Advance::Badarg => {
                self.task.interp.finish_resident_yielding_portable_hash()?;
                Ok(dreamvm_error::YieldingPortableHashStep::Badarg)
            }
            Advance::Progress(Progress::Pending { work_charged }) => pending(work_charged),
            Advance::Progress(Progress::NeedCapacity { work_charged, need }) => {
                match self
                    .task
                    .interp
                    .reserve_resident_yielding_portable_hash(need)
                {
                    Ok(()) if work_charged == 0 => {
                        // Successful capacity preparation has not hashed an
                        // event. Retain the ordinary yielded continuation,
                        // without inventing a visible hash-work reduction.
                        Ok(dreamvm_error::YieldingPortableHashStep::Pending { work: 0 })
                    }
                    Ok(()) | Err(dreamvm_error::YieldingResumeFailure::Allocation) => {
                        pending(work_charged)
                    }
                    Err(failure) => Err(failure),
                }
            }
            Advance::Progress(Progress::NeedResidentSemanticRoot {
                work_charged,
                frame: _,
                need: _,
                placeholder_prepared: false,
            }) => pending(work_charged),
            Advance::Progress(Progress::NeedResidentSemanticRoot {
                work_charged,
                frame,
                need,
                placeholder_prepared: true,
            }) => {
                let lease = self.resident.context.state.term_domain_lease();
                let fulfilled = self
                    .task
                    .interp
                    .with_resident_yielding_portable_hash_session(source, algorithm, |session| {
                        self.heap_scope
                            .fulfill_portable_hash_resident_semantic_root(
                                lease, session, frame, &need,
                            )
                    });
                match fulfilled {
                    Ok(Ok(()))
                    | Ok(Err(dreamvm_term::RegionSetPortableHashRejection::Capacity)) => {}
                    Ok(Err(_)) | Err(_) => {
                        return Err(dreamvm_error::YieldingResumeFailure::RootInventory);
                    }
                }
                pending(work_charged)
            }
            Advance::Progress(Progress::Ready { work_charged, hash }) => {
                // OTP erl_term_hashing.c completes one Small hash below its
                // 64-iteration reduction quantum; bif.c publishes make_small
                // directly. Qualify only this constant completed Hash2 case.
                // Pending, refused and compound work keep their original receipt.
                let mut completed_small = false;
                if work_charged == 1
                    && matches!(
                        algorithm,
                        dreamvm_error::YieldingPortableHashAlgorithm::Hash2
                    )
                {
                    self.task
                        .interp
                        .with_resident_yielding_portable_hash_session(
                            source,
                            algorithm,
                            |session| {
                                if session.root_count() == 1 {
                                    session.visit_roots_mut(|word| {
                                        completed_small = self
                                            .heap_scope
                                            .with_term_ref(*word, |term| term.as_small())
                                            .is_ok_and(|value| value.is_some());
                                    });
                                }
                                Ok::<(), core::convert::Infallible>(())
                            },
                        )?
                        .unwrap_or_else(|never| match never {});
                }
                self.task.interp.finish_resident_yielding_portable_hash()?;
                Ok(dreamvm_error::YieldingPortableHashStep::Ready {
                    hash,
                    work: if completed_small {
                        0
                    } else {
                        work(work_charged)
                    },
                })
            }
        }
    }

    fn reductions_remaining(&self) -> Result<u32, dreamvm_error::YieldingResumeFailure> {
        Ok(u32::try_from(self.task.interp.fcalls.max(0)).unwrap_or(u32::MAX))
    }

    fn with_etf_encode_reader(
        &mut self,
        source: dreamvm_error::YieldingRootId,
        visit: &mut dreamvm_error::YieldingEtfEncodeReader<'_>,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        #[cfg(all(test, feature = "beam", feature = "test-observability"))]
        fenced_encode_tests::note_reader(self);
        self.task.interp.with_resident_etf_encode_reader(
            self.heap_scope,
            self.resident.context.state.term_domain_lease(),
            source,
            visit,
        )
    }

    fn etf_term_class(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<dreamvm_term::LexicalTermClass, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_etf_term_class(self.heap_scope, root)
    }

    fn socket_message_address(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<
        dreamvm_term::LexicalSocketField<dreamvm_term::LexicalSocketAddress>,
        dreamvm_error::YieldingResumeFailure,
    > {
        self.task
            .interp
            .resident_yielding_socket_message_address(self.heap_scope, root)
    }

    fn socket_message_iov_prefix(
        &mut self,
        root: dreamvm_error::YieldingRootId,
        max_cells: usize,
    ) -> Result<
        dreamvm_term::LexicalSocketField<dreamvm_term::LexicalSocketIovPrefix>,
        dreamvm_error::YieldingResumeFailure,
    > {
        self.task
            .interp
            .resident_yielding_socket_message_iov_prefix(self.heap_scope, root, max_cells)
    }

    fn socket_message_controls(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<
        dreamvm_term::LexicalSocketField<Vec<dreamvm_term::LexicalSocketControlMessage>>,
        dreamvm_error::YieldingResumeFailure,
    > {
        self.task
            .interp
            .resident_yielding_socket_message_controls(self.heap_scope, root)
    }

    fn etf_identity(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<dreamvm_error::YieldingEtfIdentity>, dreamvm_error::YieldingResumeFailure>
    {
        self.task
            .interp
            .resident_yielding_etf_identity(self.heap_scope, root)
    }

    fn etf_fun_header(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<dreamvm_term::OwnedTermFunHeader>, dreamvm_error::YieldingResumeFailure>
    {
        self.task
            .interp
            .resident_yielding_etf_fun_header(self.heap_scope, root)
    }

    fn retain_etf_fun_environment(
        &mut self,
        root: dreamvm_error::YieldingRootId,
        index: usize,
    ) -> Result<dreamvm_error::YieldingRootId, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .retain_resident_yielding_etf_fun_environment(self.heap_scope, root, index)
    }

    fn etf_native_record_header(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<
        Option<dreamvm_term::OwnedTermNativeRecordHeader>,
        dreamvm_error::YieldingResumeFailure,
    > {
        self.task
            .interp
            .resident_yielding_etf_native_record_header(self.heap_scope, root)
    }

    fn retain_etf_native_record_value_at(
        &mut self,
        root: dreamvm_error::YieldingRootId,
        index: usize,
    ) -> Result<dreamvm_error::YieldingRootId, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .retain_resident_yielding_etf_native_record_value_at(self.heap_scope, root, index)
    }

    fn etf_bitstring_len(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<u64>, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_etf_bitstring_len(self.heap_scope, root)
    }

    fn etf_iovec_scattered_payload(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<bool>, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_etf_iovec_scattered_payload(self.heap_scope, root)
    }

    fn etf_iovec_binary_source(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<
        Option<dreamvm_term::PreparedResidentBinaryMatchSource>,
        dreamvm_error::YieldingResumeFailure,
    > {
        self.task
            .interp
            .resident_yielding_etf_iovec_binary_source(self.heap_scope, root)
    }

    fn etf_bitstring_chunk(
        &mut self,
        root: dreamvm_error::YieldingRootId,
        bit_offset: u64,
        width: u8,
    ) -> Result<Option<u64>, dreamvm_error::YieldingResumeFailure> {
        self.task.interp.resident_yielding_etf_bitstring_chunk(
            self.heap_scope,
            root,
            bit_offset,
            width,
        )
    }

    fn retain_etf_nil_root(
        &mut self,
    ) -> Result<dreamvm_error::YieldingRootId, dreamvm_error::YieldingResumeFailure> {
        self.task.interp.retain_resident_yielding_nil_root()
    }

    fn etf_identity_domain(
        &mut self,
    ) -> Result<dreamvm_term::VmIdentityDomain, dreamvm_error::YieldingResumeFailure> {
        Ok(self.resident.context.state.identity_domain().clone())
    }

    fn resolve_etf_atom(
        &mut self,
        atom: &erly_symbols::Atom,
        admission: dreamvm_error::YieldingEtfAdmission,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        let table = self.resident.context.state.atom_table();
        Ok(match admission {
            dreamvm_error::YieldingEtfAdmission::ExistingOnly
            | dreamvm_error::YieldingEtfAdmission::ActiveOnly => {
                table.contains_existing(atom.as_str())
            }
            dreamvm_error::YieldingEtfAdmission::Admit => table.intern(atom.as_str()).is_ok(),
        })
    }

    fn resolve_etf_export(
        &mut self,
        module: &erly_symbols::Atom,
        function: &erly_symbols::Atom,
        arity: u32,
        admission: dreamvm_error::YieldingEtfAdmission,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        let lookup = self.resident.context.state.export_lookup();
        match admission {
            dreamvm_error::YieldingEtfAdmission::ExistingOnly
            | dreamvm_error::YieldingEtfAdmission::ActiveOnly => Ok(lookup
                .is_some_and(|lookup| lookup.is_etf_export_entry_active(module, function, arity))),
            dreamvm_error::YieldingEtfAdmission::Admit => {
                if let Some(lookup) = lookup {
                    lookup.stage_etf_export_entries(&[(module.clone(), function.clone(), arity)]);
                }
                Ok(true)
            }
        }
    }

    fn recover_etf_magic(
        &mut self,
        reference: &dreamvm_term::Ref,
    ) -> Result<Option<dreamvm_term::MagicPayload>, dreamvm_error::YieldingResumeFailure> {
        Ok(self
            .resident
            .context
            .state
            .identity_domain()
            .recover_magic_reference(reference))
    }

    fn save_etf_magic_reference(
        &mut self,
        reference: &dreamvm_term::Ref,
        payload: &dreamvm_term::MagicPayload,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        Ok(payload.save_reference(reference).is_ok())
    }

    fn root_hash(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<u64, dreamvm_error::YieldingResumeFailure> {
        #[cfg(test)]
        yielding_slice_tests::observe_iterator_hash(self);
        self.task
            .interp
            .resident_yielding_root_hash(self.heap_scope, root)
    }

    fn binary_len(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<usize>, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_binary_len(self.heap_scope, root)
    }

    fn try_decode_etf_in_young_cursor(
        &mut self,
        input: &dreamvm_term::RegionSetBinaryInput,
        options: dreamvm_error::YieldingEtfDecodeOptions,
    ) -> Result<dreamvm_error::YieldingEtfCursorDecode, dreamvm_error::YieldingResumeFailure> {
        self.try_decode_etf_in_young_cursor_premeasured(input, options, None)
    }

    fn try_decode_etf_in_young_cursor_premeasured(
        &mut self,
        input: &dreamvm_term::RegionSetBinaryInput,
        options: dreamvm_error::YieldingEtfDecodeOptions,
        premeasured: Option<dreamvm_error::YieldingEtfPremeasure>,
    ) -> Result<dreamvm_error::YieldingEtfCursorDecode, dreamvm_error::YieldingResumeFailure> {
        use dreamvm_bif_erlang::SelectedEtfCursorBuild as Build;
        use dreamvm_error::YieldingEtfCursorDecode as Outcome;
        let remaining = self.task.interp.fcalls;
        let domain = self.resident.context.state.identity_domain().clone();
        let maximum_work = usize::try_from(remaining.max(0))
            .unwrap_or(usize::MAX)
            .saturating_sub(2)
            .saturating_mul(128);
        if let Some(measure) = premeasured.filter(|measure| {
            measure.input_len == input.as_bytes().len()
                && measure.safe == options.safe
                && measure.used == options.used
                && measure.max_depth == options.max_term_depth
                && measure.max_size_bytes == options.max_term_size
                && measure.work_charged <= maximum_work
                && measure.bytes_used <= maximum_work.saturating_mul(8)
        }) {
            dreamvm_term::refresh_young_alloc_occupancy(
                self.heap_scope
                    .collection_heap_words()
                    .contiguous_young_words(),
            );
            if dreamvm_gc::request_young_capacity(measure.physical_words) {
                match self.resident.ensure_running_young_cursor_capacity(
                    self.task,
                    self.heap_scope,
                    measure.direct_words,
                    measure.cold_slots,
                ) {
                    Ok(()) => {}
                    Err(dreamvm_term::RegionSetTermBuildRejection::Capacity) => {
                        return Ok(Outcome::SystemLimit);
                    }
                    Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                        return Ok(Outcome::Unsupported);
                    }
                    Err(_) => return Err(dreamvm_error::YieldingResumeFailure::Build),
                }
            }
        }
        let attempt = dreamvm_bif_erlang::try_build_etf_in_young_cursor_premeasured(
            self.heap_scope,
            self.resident.context.state.atom_table(),
            &domain,
            input,
            options,
            remaining,
            premeasured,
            || {
                self.task.interp.prepare_resident_yielding_build_target(
                    dreamvm_error::YieldingBuildTarget::Return,
                )
            },
        )?;
        Ok(match attempt {
            Build::Returned {
                built,
                target,
                work_charged,
            } => {
                #[cfg(test)]
                ActiveBeamKernelResidentScope::observe_etf_cursor_return();
                self.task
                    .interp
                    .resident_yielding_build_result_partition(target)
                    .publish(built);
                Outcome::Returned { work_charged }
            }
            Build::Unsupported => Outcome::Unsupported,
            Build::Badarg => Outcome::Badarg,
            Build::SystemLimit => Outcome::SystemLimit,
            Build::Retry(premeasure) => Outcome::Retry(premeasure),
        })
    }

    fn retain_binary_input(
        &mut self,
        root: dreamvm_error::YieldingRootId,
        maximum_bytes: usize,
    ) -> Result<Option<dreamvm_term::RegionSetBinaryInput>, dreamvm_error::YieldingResumeFailure>
    {
        self.task
            .interp
            .retain_resident_yielding_binary_input(self.heap_scope, root, maximum_bytes)
    }

    fn prepend_binary_part(
        &mut self,
        subject: dreamvm_error::YieldingRootId,
        parts: dreamvm_error::YieldingRootId,
        byte_start: u64,
        byte_len: u64,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        self.prepend_binary_parts(subject, parts, &[(byte_start, byte_len)])
    }

    fn prepend_binary_parts(
        &mut self,
        subject: dreamvm_error::YieldingRootId,
        parts: dreamvm_error::YieldingRootId,
        ranges: &[(u64, u64)],
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        if ranges.is_empty() {
            return Ok(());
        }
        if self
            .task
            .interp
            .try_prepend_resident_yielding_binary_parts(self.heap_scope, subject, parts, ranges)?
        {
            return Ok(());
        }
        let mut resolved = Vec::new();
        resolved
            .try_reserve_exact(ranges.len())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        for &(byte_start, byte_len) in ranges {
            let Some(pair) = self.task.interp.resident_yielding_binary_part_source(
                self.heap_scope,
                subject,
                byte_start,
                byte_len,
            )?
            else {
                return Err(dreamvm_error::YieldingResumeFailure::Projection);
            };
            resolved.push(pair);
        }
        let plan = PreparedTermBuildPlan::build(2, move |builder, roots| {
            let mut list = builder.existing(
                roots
                    .last()
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let source_root = roots
                .first()
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?;
            for (source, part) in &resolved {
                let head = builder.binary_match_value_from_root(source_root, source, part)?;
                list = builder.cons(head, list)?;
            }
            builder.select_result(list)
        })
        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        self.install_term_plan(
            plan,
            &[subject, parts],
            dreamvm_error::YieldingBuildTarget::Retained(parts),
        )
    }

    fn prepend_match_pairs(
        &mut self,
        matches: dreamvm_error::YieldingRootId,
        pairs: &[(u64, u64)],
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        if pairs.is_empty() {
            return Ok(());
        }
        let max_small = u64::try_from(dreamvm_term::fixnum::FIXNUM_MAX).unwrap_or(0);
        if pairs
            .iter()
            .all(|&(pos, len)| pos <= max_small && len <= max_small)
            && self.task.interp.try_prepend_resident_yielding_match_pairs(
                self.heap_scope,
                matches,
                pairs,
            )?
        {
            return Ok(());
        }
        let plan = dreamvm_error::build_prepend_match_pairs_plan(pairs)
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        self.install_term_plan(
            plan,
            &[matches],
            dreamvm_error::YieldingBuildTarget::Retained(matches),
        )
    }

    fn install_return_ok_bytes(
        &mut self,
        bytes: Vec<u8>,
        binary_mode: bool,
        header: u32,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let ok_atom = self
            .resident
            .context
            .state
            .atom_table()
            .intern("ok")
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        let word_proof = dreamvm_term::execution_word_proof();
        let ok_word = word_proof
            .atom(ok_atom.index())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        let nil_word = word_proof.nil();
        let header_len = header as usize;
        let (payload_words, cold_slots) = if binary_mode && header_len == 0 {
            if bytes.len() <= 64 {
                (2 + bytes.len().div_ceil(8), 0)
            } else {
                (6, 1)
            }
        } else if binary_mode && header_len <= bytes.len() {
            let tail_len = bytes.len() - header_len;
            if tail_len <= 64 {
                (
                    (2 + tail_len.div_ceil(8)).saturating_add(header_len.saturating_mul(2)),
                    0,
                )
            } else {
                (6usize.saturating_add(header_len.saturating_mul(2)), 1)
            }
        } else {
            (bytes.len().saturating_mul(2), 0)
        };
        let Some(needed_words) = payload_words.checked_add(3) else {
            return Err(dreamvm_error::YieldingResumeFailure::Build);
        };
        let mut bytes_slot = Some(bytes);
        let built = self
            .heap_scope
            .with_young_built_term(needed_words, cold_slots, |cursor| {
                let mut owned = bytes_slot
                    .take()
                    .expect("bytes available for direct young build");
                let payload = if binary_mode && header_len == 0 {
                    let bit_len = u64::try_from(owned.len())
                        .ok()
                        .and_then(|len| len.checked_mul(8))
                        .ok_or(RegionSetTermBuildRejection::Capacity)?;
                    cursor.alloc_owned_heap_bitstring(owned, bit_len)?
                } else if binary_mode && header_len <= owned.len() {
                    let tail_len = owned.len() - header_len;
                    if tail_len > 64 {
                        let bit_len = u64::try_from(tail_len)
                            .ok()
                            .and_then(|len| len.checked_mul(8))
                            .ok_or(RegionSetTermBuildRejection::Capacity)?;
                        if header_len <= 16 {
                            let mut prefix = [0u8; 16];
                            prefix[..header_len].copy_from_slice(&owned[..header_len]);
                            owned.drain(..header_len);
                            let tail = cursor.alloc_owned_heap_bitstring(owned, bit_len)?;
                            cursor.alloc_byte_list(&prefix[..header_len], tail)?
                        } else {
                            let tail_bytes = owned.split_off(header_len);
                            let tail = cursor.alloc_owned_heap_bitstring(tail_bytes, bit_len)?;
                            cursor.alloc_byte_list(&owned, tail)?
                        }
                    } else {
                        let tail = cursor.alloc_heap_binary(&owned[header_len..])?;
                        cursor.alloc_byte_list(&owned[..header_len], tail)?
                    }
                } else {
                    cursor.alloc_byte_list(&owned, nil_word)?
                };
                cursor.alloc_tuple_from_slice(&[ok_word, payload])
            })
            .map_err(|failure| match failure {
                RegionSetTermBuildRejection::Allocation => {
                    dreamvm_error::YieldingResumeFailure::Allocation
                }
                _ => dreamvm_error::YieldingResumeFailure::Build,
            })?;
        if let Some(built) = built {
            let target = self.task.interp.prepare_resident_yielding_build_target(
                dreamvm_error::YieldingBuildTarget::Return,
            )?;
            self.task
                .interp
                .resident_yielding_build_result_partition(target)
                .publish(built);
            return Ok(());
        }
        let bytes = bytes_slot
            .take()
            .expect("capacity miss leaves bytes intact for fallback");
        let plan = dreamvm_error::build_ok_bytes_plan(bytes, binary_mode, header)
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        self.install_term_plan(plan, &[], dreamvm_error::YieldingBuildTarget::Return)
    }

    fn copy_binary_window(
        &mut self,
        root: dreamvm_error::YieldingRootId,
        start: usize,
        destination: &mut [u8],
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        self.task.interp.copy_resident_yielding_binary_window(
            self.heap_scope,
            root,
            start,
            destination,
        )
    }

    fn visit_binary_window(
        &mut self,
        root: dreamvm_error::YieldingRootId,
        start: usize,
        len: usize,
        visitor: &mut dyn dreamvm_error::YieldingBinaryWindowVisitor,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        #[cfg(all(test, feature = "beam", feature = "test-observability"))]
        bitstring_window_tests::observe_window(self, root, start, len);
        self.task.interp.visit_resident_yielding_binary_window(
            self.heap_scope,
            root,
            start,
            len,
            visitor,
        )
    }

    fn visit_binary_window_pair(
        &mut self,
        left: dreamvm_error::YieldingRootId,
        left_start: usize,
        right: dreamvm_error::YieldingRootId,
        right_start: usize,
        len: usize,
        visitor: &mut dyn dreamvm_error::YieldingBinaryWindowPairVisitor,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        self.task.interp.visit_resident_yielding_binary_window_pair(
            self.heap_scope,
            left,
            left_start,
            right,
            right_start,
            len,
            visitor,
        )
    }

    fn small_integer(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<i64>, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_small_integer(self.heap_scope, root)
    }

    fn number(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<dreamvm_term::RegionSetNumber>, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_number(self.heap_scope, root)
    }

    fn integer_sign_magnitude(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<dreamvm_term::RegionSetIntegerSignMagnitude, dreamvm_error::YieldingResumeFailure>
    {
        self.task
            .interp
            .resident_yielding_integer_sign_magnitude(self.heap_scope, root)
    }

    fn copy_integer_limb_window(
        &mut self,
        root: dreamvm_error::YieldingRootId,
        start: usize,
        destination: &mut [u64],
    ) -> Result<Option<usize>, dreamvm_error::YieldingResumeFailure> {
        self.task.interp.resident_yielding_integer_limb_window(
            self.heap_scope,
            root,
            start,
            destination,
        )
    }

    fn atom_identity(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<erly_symbols::Atom>, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_atom_identity(self.heap_scope, root)
    }

    fn owner_resource_map_fields(
        &mut self,
        root: dreamvm_error::YieldingRootId,
        caller: &dreamvm_term::Pid,
        read_number: bool,
    ) -> Result<
        Option<dreamvm_term::RegionSetOwnerResourceMapFields>,
        dreamvm_error::YieldingResumeFailure,
    > {
        self.task
            .interp
            .resident_yielding_owner_resource_map_fields(self.heap_scope, root, caller, read_number)
    }

    fn resource_ref(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<Option<dreamvm_term::ResourceRef>, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .resident_yielding_resource_ref(self.heap_scope, root)
    }

    fn take_owned_roots(
        &mut self,
        roots: &[dreamvm_error::YieldingRootId],
    ) -> Result<Vec<dreamvm_term::OwnedTerm>, dreamvm_error::YieldingResumeFailure> {
        if roots.is_empty() {
            return Ok(Vec::new());
        }
        self.task.interp.validate_resident_yielding_roots(roots)?;
        let (x_extent, y_extent) = self.task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(
            self.resident.process(),
            &self.task.interp,
            x_extent,
            y_extent,
            self.task.parked_apply_task(),
        );
        self.resident
            .with_running_root_inventory(
                self.task,
                x_extent,
                y_extent,
                root_plan,
                |term_lease, inventory| {
                    inventory.take_owned_yielding_roots(self.heap_scope, term_lease, roots)
                },
            )
            .map_err(|_| dreamvm_error::YieldingResumeFailure::RootInventory)?
    }

    fn install_map_snapshot_batch(
        &mut self,
        snapshot: dreamvm_error::YieldingMapSnapshotId,
        accumulator: dreamvm_error::YieldingRootId,
        limit: usize,
    ) -> Result<dreamvm_error::YieldingMapSnapshotBatchStep, dreamvm_error::YieldingResumeFailure>
    {
        if limit == 0 || limit > 64 {
            return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
        }
        if let Some(mut prepared) = self
            .task
            .interp
            .prepare_resident_yielding_map_snapshot_batch(snapshot, accumulator, limit)?
        {
            let pins = self.task.interp.pin_resident_yielding_roots(
                self.heap_scope,
                &[prepared.map_root(), prepared.accumulator_root()],
            )?;
            let owner_batch = prepared.take_owner_batch();
            let owner_batch = match self
                .heap_scope
                .try_scalar_snapshot_batch_tail(
                    self.resident.context.state.term_domain_lease(),
                    pins,
                    owner_batch,
                )
                .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?
            {
                Ok(Some((built, associations, has_more, batch))) => {
                    self.task
                        .interp
                        .resident_yielding_map_snapshot_batch_result_partition(
                            prepared,
                            associations,
                            batch,
                        )
                        .publish(built);
                    if !has_more {
                        self.task
                            .interp
                            .retire_resident_yielding_map_snapshot(snapshot);
                    }
                    return Ok(dreamvm_error::YieldingMapSnapshotBatchStep::Advanced {
                        associations,
                        has_more,
                    });
                }
                Ok(None) => None,
                Err(batch) => Some(batch),
            };
            if let Some(owner_batch) = owner_batch {
                let local = self
                    .task
                    .interp
                    .resident_yielding_root_category_ordinals(&[
                        prepared.map_root(),
                        prepared.accumulator_root(),
                    ])?;
                let (x_extent, y_extent) = self.task.interp.suspended_execution_root_extents();
                let root_plan = RootCountPlan::running(
                    self.resident.process(),
                    &self.task.interp,
                    x_extent,
                    y_extent,
                    self.task.parked_apply_task(),
                );
                let map_ordinal = root_plan
                    .yielding_bif_complete_ordinal(local[0])
                    .map_err(|_| dreamvm_error::YieldingResumeFailure::RootInventory)?;
                let accumulator_ordinal = root_plan
                    .yielding_bif_complete_ordinal(local[1])
                    .map_err(|_| dreamvm_error::YieldingResumeFailure::RootInventory)?;
                let authority = self
                    .task
                    .interp
                    .current_dispatch_literal_semantic_authority()
                    .ok_or(dreamvm_error::YieldingResumeFailure::Projection)?;
                let committed = authority
                    .consume(|capability| {
                        self.resident.with_running_root_inventory(
                            self.task,
                            x_extent,
                            y_extent,
                            root_plan,
                            |term_lease, inventory| {
                                let mut retained_zero_roots = None;
                                let built = self.heap_scope.install_scalar_snapshot_batch(
                                    term_lease,
                                    map_ordinal,
                                    accumulator_ordinal,
                                    owner_batch,
                                    &capability,
                                    |admission| {
                                        let inventory = inventory.admit(admission)?;
                                        let (roots, zero_roots, refresh) =
                                            inventory.into_process_region_collection_parts();
                                        retained_zero_roots = Some(zero_roots);
                                        Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(
                                            (roots, refresh),
                                        )
                                    },
                                );
                                drop(retained_zero_roots);
                                built
                            },
                        )
                    })
                    .map_err(|_| dreamvm_error::YieldingResumeFailure::RootInventory)?
                    .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
                if let Some((built, associations, has_more, batch)) = committed {
                    self.task
                        .interp
                        .resident_yielding_map_snapshot_batch_result_partition(
                            prepared,
                            associations,
                            batch,
                        )
                        .publish(built);
                    if !has_more {
                        self.task
                            .interp
                            .retire_resident_yielding_map_snapshot(snapshot);
                    }
                    return Ok(dreamvm_error::YieldingMapSnapshotBatchStep::Advanced {
                        associations,
                        has_more,
                    });
                }
            }
        }
        Ok(
            match self.install_map_snapshot_step(snapshot, accumulator)? {
                dreamvm_error::YieldingMapSnapshotStep::Pending { reductions } => {
                    dreamvm_error::YieldingMapSnapshotBatchStep::Pending { reductions }
                }
                dreamvm_error::YieldingMapSnapshotStep::End => {
                    dreamvm_error::YieldingMapSnapshotBatchStep::End
                }
                dreamvm_error::YieldingMapSnapshotStep::Advanced { has_more } => {
                    dreamvm_error::YieldingMapSnapshotBatchStep::Advanced {
                        associations: 1,
                        has_more,
                    }
                }
            },
        )
    }

    fn install_map_snapshot_step(
        &mut self,
        snapshot: dreamvm_error::YieldingMapSnapshotId,
        accumulator: dreamvm_error::YieldingRootId,
    ) -> Result<dreamvm_error::YieldingMapSnapshotStep, dreamvm_error::YieldingResumeFailure> {
        let mut renewed_zero_work_admissions = 0_usize;
        while !self
            .task
            .interp
            .resident_yielding_map_snapshot_is_ready(snapshot)?
        {
            let progress = {
                let term_context = dreamvm_process::ProcessTermContext::new(self.heap_scope);
                let lease = self.resident.context.state.term_domain_lease();
                self.task
                    .interp
                    .start_or_resume_resident_yielding_map_snapshot(
                        &term_context,
                        lease,
                        snapshot,
                        64,
                    )?
            };
            use dreamvm_term::PreparedResidentMapSnapshotProgress as Progress;
            let pending = |reductions: usize| {
                Ok(dreamvm_error::YieldingMapSnapshotStep::Pending {
                    reductions: reductions.max(1),
                })
            };
            match progress {
                Progress::Pending { work_charged } => return pending(work_charged),
                Progress::NeedPairCapacity { work_charged, .. } => {
                    match self.task.interp.reserve_resident_yielding_map_snapshot(
                        snapshot,
                        dreamvm_interp::YieldingMapSnapshotReservation::Pair,
                    ) {
                        Ok(()) | Err(dreamvm_error::YieldingResumeFailure::Allocation) => {
                            return pending(work_charged);
                        }
                        Err(failure) => return Err(failure),
                    }
                }
                Progress::NeedResidentIdentityCapacity { work_charged } => {
                    match self.task.interp.reserve_resident_yielding_map_snapshot(
                        snapshot,
                        dreamvm_interp::YieldingMapSnapshotReservation::ResidentIdentity,
                    ) {
                        Ok(()) | Err(dreamvm_error::YieldingResumeFailure::Allocation) => {
                            return pending(work_charged);
                        }
                        Err(failure) => return Err(failure),
                    }
                }
                Progress::NeedScheduleCapacity { work_charged } => {
                    match self.task.interp.reserve_resident_yielding_map_snapshot(
                        snapshot,
                        dreamvm_interp::YieldingMapSnapshotReservation::Schedule,
                    ) {
                        Ok(()) | Err(dreamvm_error::YieldingResumeFailure::Allocation) => {
                            return pending(work_charged);
                        }
                        Err(failure) => return Err(failure),
                    }
                }
                Progress::NeedResidentSemanticRoot { work_charged, need } => {
                    let mut admission = self
                        .task
                        .interp
                        .prepare_resident_yielding_map_snapshot_semantic_root(snapshot, need)?;
                    let lexical_authority = self
                        .task
                        .interp
                        .current_dispatch_literal_semantic_authority()
                        .ok_or(dreamvm_error::YieldingResumeFailure::Projection)?;
                    let term_lease = self.resident.context.state.term_domain_lease();
                    let fulfilled = lexical_authority.consume(|capability| {
                        self.task
                            .interp
                            .with_resident_yielding_map_snapshot_semantic_root_slots(
                                &mut admission,
                                |generation, source_role, need, source, target| {
                                    self.heap_scope
                                        .fulfill_nonmoving_lexical_map_update_resident_semantic_root(
                                            term_lease,
                                            &capability,
                                            source,
                                            generation,
                                            source_role,
                                            need,
                                            target,
                                        )
                                },
                            )
                    });
                    match fulfilled {
                        Ok(Ok(())) => {
                            self.task
                                .interp
                                .finish_resident_yielding_map_snapshot_semantic_root(admission)?;
                            // The scoped read has ended and its exact root role
                            // has committed. Renew the zero-work admission, up
                            // to a fixed count, instead of ending the slice.
                            if work_charged == 0
                                && renewed_zero_work_admissions < 128
                                && self.task.interp.fcalls > 1
                            {
                                renewed_zero_work_admissions += 1;
                                continue;
                            }
                        }
                        Ok(Err(
                            dreamvm_gc::ProcessRegionMapUpdateSemanticRootFailure::Resolve(
                                dreamvm_term::PreparedMapUpdateSemanticPlanRejection::Allocation,
                            ),
                        )) => {
                            self.task
                                .interp
                                .cancel_resident_yielding_map_snapshot_semantic_root(admission)?;
                        }
                        Ok(Err(_)) | Err(_) => {
                            self.task
                                .interp
                                .cancel_resident_yielding_map_snapshot_semantic_root(admission)?;
                            return Err(dreamvm_error::YieldingResumeFailure::RootInventory);
                        }
                    }
                    return pending(work_charged);
                }
                Progress::RetireDuplicateResidentRoot {
                    work_charged,
                    duplicate_role,
                    canonical_role,
                } => {
                    self.task
                        .interp
                        .retire_resident_yielding_map_snapshot_duplicate_root(
                            snapshot,
                            duplicate_role,
                            canonical_role,
                        )?;
                    return pending(work_charged);
                }
                Progress::Ready { .. } => {
                    // The semantic loan has ended and the exact ready entry is
                    // retained. Publish it through the same inventory path. The
                    // ordering work is the BIF's own and OTP bills it at the BIF's
                    // rate, so the snapshot adds no reductions of its own.
                    break;
                }
                Progress::End { work_charged: _ } => {
                    self.task
                        .interp
                        .retire_resident_yielding_map_snapshot(snapshot);
                    return Ok(dreamvm_error::YieldingMapSnapshotStep::End);
                }
            }
        }
        let prepared = self
            .task
            .interp
            .prepare_resident_yielding_map_snapshot_step(snapshot, accumulator)?;
        if matches!(
            prepared.role(),
            dreamvm_error::YieldingMapSnapshotRole::Key
                | dreamvm_error::YieldingMapSnapshotRole::Value
        ) {
            let plan = PreparedTermBuildPlan::build(2, |builder, roots| {
                let item = builder.existing(
                    roots
                        .get(0)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let accumulator = builder.existing(
                    roots
                        .get(1)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let output = builder.cons(item, accumulator)?;
                builder.select_result(output)
            })
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
            let built = self.build_plan_with_lexical_yielding_map_refresh(plan, &prepared)?;
            let has_more = prepared.has_more();
            let snapshot = prepared.snapshot();
            self.task
                .interp
                .resident_yielding_map_snapshot_result_partition(prepared)
                .publish(built);
            if !has_more {
                self.task
                    .interp
                    .retire_resident_yielding_map_snapshot(snapshot);
            }
            return Ok(dreamvm_error::YieldingMapSnapshotStep::Advanced { has_more });
        }
        let plan = PreparedTermBuildPlan::build(3, move |builder, roots| {
            let accumulator = builder.existing(
                roots
                    .last()
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let key = builder.existing(
                roots
                    .first()
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let value = builder.existing(
                roots
                    .get(1)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let item = builder.tuple(&[key, value])?;
            let output = builder.cons(item, accumulator)?;
            builder.select_result(output)
        })
        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        let built = self.build_plan_with_lexical_yielding_map_refresh(plan, &prepared)?;
        let has_more = prepared.has_more();
        let snapshot = prepared.snapshot();
        self.task
            .interp
            .resident_yielding_map_snapshot_result_partition(prepared)
            .publish(built);
        if !has_more {
            self.task
                .interp
                .retire_resident_yielding_map_snapshot(snapshot);
        }
        Ok(dreamvm_error::YieldingMapSnapshotStep::Advanced { has_more })
    }

    fn open_map_snapshot(
        &mut self,
        map: dreamvm_error::YieldingRootId,
        direction: dreamvm_error::YieldingMapSnapshotDirection,
        role: dreamvm_error::YieldingMapSnapshotRole,
        order: dreamvm_error::YieldingMapSnapshotOrder,
    ) -> Result<Option<dreamvm_error::YieldingMapSnapshotId>, dreamvm_error::YieldingResumeFailure>
    {
        #[cfg(all(test, feature = "beam"))]
        yielding_slice_tests::observe_printer_snapshot(self, order);
        self.task.interp.open_resident_yielding_map_snapshot(
            self.heap_scope,
            map,
            direction,
            role,
            order,
        )
    }

    fn select_map_value(
        &mut self,
        map: dreamvm_error::YieldingRootId,
        key: dreamvm_error::YieldingRootId,
        target: dreamvm_error::YieldingRootId,
    ) -> Result<dreamvm_error::YieldingMapValueStep, dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::{YieldingMapValueStep as Step, YieldingResumeFailure as Failure};
        use dreamvm_term::PreparedMapUpdateCandidateSemanticProgress as Progress;

        self.task
            .interp
            .validate_resident_yielding_map_value_target(map, key, target)?;
        #[cfg(all(test, feature = "beam", feature = "test-observability"))]
        yielding_slice_tests::observe_map_value_query(self);

        let progress = {
            let lease = self.resident.context.state.term_domain_lease();
            self.heap_scope.with_yielding_semantic_pair_loan(|loan| {
                self.task
                    .interp
                    .start_or_resume_resident_yielding_map_value(loan, lease, map, key, 64)
            })
        };
        let progress = match progress {
            Ok(progress) => progress,
            Err(Failure::Allocation) => return Ok(Step::Pending),
            Err(failure) => return Err(failure),
        };
        let mut reserve = |reservation| match self
            .task
            .interp
            .reserve_resident_yielding_semantic_pair(reservation)
        {
            Ok(()) | Err(Failure::Allocation) => Ok(Step::Pending),
            Err(failure) => Err(failure),
        };
        match progress.progress {
            Progress::Pending { .. } => return Ok(Step::Pending),
            Progress::NeedPairCapacity { .. } => {
                return reserve(dreamvm_interp::YieldingSemanticPairReservation::Pair);
            }
            Progress::NeedHashCapacity { .. } => {
                return reserve(dreamvm_interp::YieldingSemanticPairReservation::Hash);
            }
            Progress::NeedResidentIdentityCapacity { .. } => {
                return reserve(dreamvm_interp::YieldingSemanticPairReservation::ResidentIdentity);
            }
            Progress::NeedMapScheduleCapacity { .. } => {
                return reserve(dreamvm_interp::YieldingSemanticPairReservation::Schedule);
            }
            Progress::RetireDuplicateResidentRoot {
                duplicate_role,
                canonical_role,
                ..
            } => {
                self.task
                    .interp
                    .retire_resident_yielding_semantic_pair_duplicate_root(
                        duplicate_role,
                        canonical_role,
                    )?;
                return Ok(Step::Pending);
            }
            Progress::ReadyMembership { selected: None, .. }
            | Progress::ReadyRoutedMembership { found: false, .. } => {
                self.task.interp.finish_resident_yielding_semantic_pair()?;
                return Ok(Step::Missing);
            }
            Progress::ReadyMembership {
                selected: Some(_), ..
            }
            | Progress::ReadyRoutedMembership { found: true, .. } => {}
            Progress::NeedResidentSemanticRoot { .. }
            | Progress::NeedResidentSemanticRootPair { .. }
            | Progress::Ready { .. }
            | Progress::ReadyHash { .. }
            | Progress::ReadyOrder { .. } => return Err(Failure::BackendInvariant),
        }

        let selection = {
            let terms = dreamvm_process::ProcessTermContext::new(self.heap_scope);
            self.task
                .interp
                .take_resident_yielding_map_value_selection(
                    &terms,
                    self.resident.context.state.term_domain_lease(),
                    map,
                    key,
                )?
        };
        // The selection owns its qualified value. Retire the semantic pair
        // before a moving install can refresh unrelated live workspaces.
        self.task.interp.finish_resident_yielding_semantic_pair()?;
        let authority = self
            .task
            .interp
            .current_dispatch_literal_semantic_authority()
            .ok_or(Failure::Projection)?;
        let (x_extent, y_extent) = self.task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(
            self.resident.process(),
            &self.task.interp,
            x_extent,
            y_extent,
            self.task.parked_apply_task(),
        );
        let atom_table = self.resident.context.state.arc_atom_table();
        let installed = authority
            .consume(|capability| {
                let selection = match self
                    .heap_scope
                    .try_install_resident_get_map_elements_selection(
                        self.resident.context.state.term_domain_lease(),
                        selection,
                        &capability,
                    ) {
                    Ok(Ok(installed)) => return Ok(Ok(installed)),
                    Ok(Err(selection)) => selection,
                    Err((selection, failure)) => {
                        let mut retirement_incident = failure.retirement_incident;
                        if let Err(incident) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                drop(selection)
                            }))
                        {
                            crate::host_attachment::retire_panic_contained(incident);
                            retirement_incident = true;
                        }
                        let rejection = match failure.rejection {
                            dreamvm_term::RegionSetPersistentMapPairRejection::Allocation => {
                                dreamvm_term::RegionSetPersistentMapPairRejection::Allocation
                            }
                            _ => dreamvm_term::RegionSetPersistentMapPairRejection::InvalidSource,
                        };
                        return Ok(Err(
                            dreamvm_gc::ProcessRegionPersistentMapPairFailure::Install(
                                dreamvm_term::RegionSetPersistentMapPairFailure {
                                    rejection,
                                    retirement_incident,
                                },
                            ),
                        ));
                    }
                };
                self.resident.with_running_root_inventory(
                    self.task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        let mut retained_zero_roots = None;
                        let result = self.heap_scope.install_get_map_elements_selection(
                            term_lease,
                            selection,
                            &capability,
                            |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                            |admission| {
                                let inventory = inventory.admit(admission)?;
                                let (roots, zero_roots) =
                                    inventory.into_process_region_install_parts();
                                retained_zero_roots = Some(zero_roots);
                                Ok::<_, crate::root_inventory::RootInventoryAdmissionError>(roots)
                            },
                        );
                        drop(retained_zero_roots);
                        result
                    },
                )
            })
            .map_err(|_| Failure::RootInventory)?;
        let installed = match installed {
            Ok(installed) => installed,
            Err(dreamvm_gc::ProcessRegionPersistentMapPairFailure::Inventory(
                crate::root_inventory::RootInventoryAdmissionError::Allocation,
            ))
            | Err(
                dreamvm_gc::ProcessRegionPersistentMapPairFailure::RootScratchAllocationFailure,
            )
            | Err(dreamvm_gc::ProcessRegionPersistentMapPairFailure::Install(
                dreamvm_term::RegionSetPersistentMapPairFailure {
                    rejection: dreamvm_term::RegionSetPersistentMapPairRejection::Allocation,
                    retirement_incident: false,
                },
            )) => return Ok(Step::Pending),
            Err(_) => return Err(Failure::RootInventory),
        };
        self.task
            .interp
            .publish_resident_yielding_map_value(map, key, target, installed)?;
        #[cfg(all(test, feature = "beam", feature = "test-observability"))]
        yielding_slice_tests::observe_map_value_selection(self);
        Ok(Step::Found)
    }

    fn flat_map_merge_reuse(
        &mut self,
        maps: [dreamvm_error::YieldingRootId; 2],
    ) -> Result<dreamvm_error::YieldingFlatMergeStep, dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::{YieldingFlatMergeStep as Step, YieldingResumeFailure as Failure};
        use dreamvm_term::{
            PreparedMapUpdateCandidateSemanticProgress as Progress,
            RegionSetFlatMapMergeReuseStep as OwnerStep,
        };

        let lease = self.resident.context.state.term_domain_lease();
        let progress = match self
            .task
            .interp
            .start_or_resume_resident_yielding_flat_merge(self.heap_scope, lease, maps, 64)
        {
            Ok(progress) => progress,
            Err(Failure::Allocation) => return Ok(Step::Pending),
            Err(failure) => return Err(failure),
        };
        let step = match progress {
            OwnerStep::NotReusable => {
                self.task.interp.finish_resident_yielding_semantic_pair()?;
                return Ok(Step::NotReusable);
            }
            OwnerStep::Reused => {
                self.task.interp.finish_resident_yielding_semantic_pair()?;
                return Ok(Step::Reused);
            }
            OwnerStep::Pending(step) => {
                #[cfg(all(test, feature = "beam", feature = "test-observability"))]
                yielding_slice_tests::observe_flat_merge_pending(self);
                step
            }
        };
        let reservation = match step.progress {
            Progress::Pending { .. } => return Ok(Step::Pending),
            Progress::NeedPairCapacity { .. } => {
                dreamvm_interp::YieldingSemanticPairReservation::Pair
            }
            Progress::NeedHashCapacity { .. } => {
                dreamvm_interp::YieldingSemanticPairReservation::Hash
            }
            Progress::NeedResidentIdentityCapacity { .. } => {
                dreamvm_interp::YieldingSemanticPairReservation::ResidentIdentity
            }
            Progress::NeedMapScheduleCapacity { .. } => {
                dreamvm_interp::YieldingSemanticPairReservation::Schedule
            }
            Progress::RetireDuplicateResidentRoot {
                duplicate_role,
                canonical_role,
                ..
            } => {
                self.task
                    .interp
                    .retire_resident_yielding_semantic_pair_duplicate_root(
                        duplicate_role,
                        canonical_role,
                    )?;
                return Ok(Step::Pending);
            }
            _ => return Err(Failure::BackendInvariant),
        };
        match self
            .task
            .interp
            .reserve_resident_yielding_semantic_pair(reservation)
        {
            Ok(()) | Err(Failure::Allocation) => Ok(Step::Pending),
            Err(failure) => Err(failure),
        }
    }

    fn retain_flat_map_keys(
        &mut self,
        map: dreamvm_error::YieldingRootId,
    ) -> Result<Option<dreamvm_error::YieldingRootId>, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .retain_resident_yielding_flat_map_keys(self.heap_scope, map)
    }

    fn select_map_iteration_run(
        &mut self,
        map: dreamvm_error::YieldingRootId,
        path: [u64; 2],
        reverse: bool,
    ) -> Result<
        dreamvm_term::PreparedResidentMapIterationSelection,
        dreamvm_error::YieldingResumeFailure,
    > {
        let selection = self
            .task
            .interp
            .select_resident_yielding_map_iteration_run(self.heap_scope, map, path, reverse)?;
        #[cfg(all(test, feature = "beam"))]
        if matches!(
            &selection,
            dreamvm_term::PreparedResidentMapIterationSelection::Run(_)
        ) {
            yielding_slice_tests::observe_iterator_route(self)?;
        }
        Ok(selection)
    }

    fn open_map_iteration_entry(
        &mut self,
        map: dreamvm_error::YieldingRootId,
        run: &dreamvm_term::PreparedResidentMapIterationRun,
        member: usize,
    ) -> Result<dreamvm_error::YieldingMapSnapshotId, dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .open_resident_yielding_map_iteration_entry(map, run, member)
    }

    fn install_canonical_map(
        &mut self,
        target: dreamvm_error::YieldingRootId,
        pairs: &[(dreamvm_error::YieldingRootId, dreamvm_error::YieldingRootId)],
        order: dreamvm_error::YieldingCanonicalMapOrder,
        hashes: Option<&[u64]>,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let target_partition = self.task.interp.prepare_resident_yielding_build_target(
            dreamvm_error::YieldingBuildTarget::Retained(target),
        )?;
        let mut roots = Vec::new();
        roots
            .try_reserve_exact(pairs.len().saturating_mul(2))
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        let mut seen_keys = std::collections::HashSet::new();
        seen_keys
            .try_reserve(pairs.len())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        for (key, value) in pairs.iter().copied() {
            if key == target || value == target || !seen_keys.insert(key) {
                return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
            }
            roots.push(key);
            roots.push(value);
        }
        self.task.interp.validate_resident_yielding_roots(&roots)?;

        if let Some(hashes) = hashes {
            if order != dreamvm_error::YieldingCanonicalMapOrder::ExactUniqueAscending
                || (pairs.len() > 32 && hashes.len() != pairs.len())
                || (pairs.len() <= 32 && !hashes.is_empty())
            {
                return Err(dreamvm_error::YieldingResumeFailure::InvalidRoot);
            }
            if pairs.len() > 32 {
                roots
                    .try_reserve(1)
                    .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
                roots.insert(0, target);
                self.install_ordered_hamt_map(target_partition, &roots, hashes)?;
                self.task
                    .interp
                    .consume_resident_yielding_canonical_map_roots(pairs);
                return Ok(());
            }
        }

        let mut indices = Vec::new();
        indices
            .try_reserve_exact(pairs.len())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        if order == dreamvm_error::YieldingCanonicalMapOrder::SourceOrder {
            let mut scratch = Vec::new();
            scratch
                .try_reserve_exact(pairs.len())
                .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
            indices.extend(0..pairs.len());
            scratch.resize(pairs.len(), 0);
            let mut width = 1usize;
            while width < indices.len() {
                let stride = width
                    .checked_mul(2)
                    .ok_or(dreamvm_error::YieldingResumeFailure::Allocation)?;
                let mut start = 0usize;
                while start < indices.len() {
                    let middle = start.saturating_add(width).min(indices.len());
                    let end = start.saturating_add(stride).min(indices.len());
                    let (mut left, mut right, mut output) = (start, middle, start);
                    while left < middle && right < end {
                        let order = self.task.interp.resident_yielding_roots_total_cmp(
                            self.heap_scope,
                            pairs[indices[left]].0,
                            pairs[indices[right]].0,
                        )?;
                        scratch[output] = if order != core::cmp::Ordering::Greater {
                            let selected = indices[left];
                            left += 1;
                            selected
                        } else {
                            let selected = indices[right];
                            right += 1;
                            selected
                        };
                        output += 1;
                    }
                    while left < middle {
                        scratch[output] = indices[left];
                        left += 1;
                        output += 1;
                    }
                    while right < end {
                        scratch[output] = indices[right];
                        right += 1;
                        output += 1;
                    }
                    start = end;
                }
                std::mem::swap(&mut indices, &mut scratch);
                width = stride;
            }
            let mut read = 0usize;
            let mut write = 0usize;
            while read < indices.len() {
                let mut last = read;
                while last + 1 < indices.len()
                    && self.task.interp.resident_yielding_roots_total_cmp(
                        self.heap_scope,
                        pairs[indices[last]].0,
                        pairs[indices[last + 1]].0,
                    )? == core::cmp::Ordering::Equal
                {
                    last += 1;
                }
                indices[write] = indices[last];
                write += 1;
                read = last + 1;
            }
            indices.truncate(write);
        } else {
            indices.extend(0..pairs.len());
        }

        if indices.len() > 32 {
            let mut canonical_roots = Vec::new();
            canonical_roots
                .try_reserve_exact(indices.len().saturating_mul(2).saturating_add(1))
                .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
            let mut hashes = Vec::new();
            hashes
                .try_reserve_exact(indices.len())
                .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
            canonical_roots.push(target);
            for pair in indices {
                let (key, value) = pairs[pair];
                hashes.push(
                    self.task
                        .interp
                        .resident_yielding_root_hash(self.heap_scope, key)?,
                );
                canonical_roots.push(key);
                canonical_roots.push(value);
            }
            self.install_ordered_hamt_map(target_partition, &canonical_roots, &hashes)?;
            self.task
                .interp
                .consume_resident_yielding_canonical_map_roots(pairs);
            return Ok(());
        }

        let plan = PreparedTermBuildPlan::build(roots.len(), move |builder, local| {
            let mut ordered = Vec::new();
            ordered
                .try_reserve_exact(indices.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for pair in indices {
                let key = builder.existing(
                    local
                        .get(pair * 2)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                let value = builder.existing(
                    local
                        .get(pair * 2 + 1)
                        .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
                )?;
                ordered.push((key, value));
            }
            let map = builder.canonical_map_from_destination_ordered_roots(&ordered)?;
            builder.select_result(map)
        })
        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        let built = self.build_plan(plan, &roots)?;
        self.task
            .interp
            .resident_yielding_build_result_partition(target_partition)
            .publish(built);
        self.task
            .interp
            .consume_resident_yielding_canonical_map_roots(pairs);
        Ok(())
    }

    fn install_term_plan(
        &mut self,
        plan: PreparedTermBuildPlan,
        local_roots: &[dreamvm_error::YieldingRootId],
        target: dreamvm_error::YieldingBuildTarget,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        self.install_yielding_plan(plan, local_roots, target)
            .map(|_| ())
    }

    fn install_term_plan_with_owned_sources(
        &mut self,
        plan: PreparedTermBuildPlan,
        local_roots: &[dreamvm_error::YieldingRootId],
        owned: &[OwnedTerm],
        target: dreamvm_error::YieldingBuildTarget,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        use dreamvm_error::YieldingResumeFailure as Failure;
        use dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure as PreparationFailure;
        if self.heap_scope.is_encode_fenced() {
            return Err(Failure::Allocation);
        }
        if owned.is_empty() {
            return self.install_term_plan(plan, local_roots, target);
        }
        #[cfg(test)]
        if yielding_plan_refusal::refuse_one_plan() {
            return Err(Failure::RootInventory);
        }
        let target = self
            .task
            .interp
            .prepare_resident_yielding_build_target(target)?;
        let local = self
            .task
            .interp
            .resident_yielding_root_category_ordinals(local_roots)?;
        let (x_extent, y_extent) = self.task.interp.suspended_execution_root_extents();
        let root_plan = RootCountPlan::running(
            self.resident.process(),
            &self.task.interp,
            x_extent,
            y_extent,
            self.task.parked_apply_task(),
        );
        let root_map = root_plan
            .yielding_bif_term_build_root_map(local)
            .map_err(|_| Failure::RootInventory)?;
        let atom_table = self.resident.context.state.arc_atom_table();
        let built = self
            .resident
            .with_running_root_inventory(
                self.task,
                x_extent,
                y_extent,
                root_plan,
                |term_lease, inventory| {
                    let mut retained_zero_roots = None;
                    let prepared = self
                        .heap_scope
                        .prepare_borrowed_owned_term_term_build_with_roots(
                            term_lease,
                            owned,
                            plan,
                            |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                            root_map,
                            |admission| {
                                let inventory = inventory.admit(admission).map_err(|_| ())?;
                                let (roots, zero_roots) =
                                    inventory.into_process_region_install_parts();
                                retained_zero_roots = Some(zero_roots);
                                Ok::<_, ()>(roots)
                            },
                        )
                        .map_err(|error| match error {
                            PreparationFailure::Inventory(_) => Failure::RootInventory,
                            PreparationFailure::Build(_) => Failure::Build,
                            PreparationFailure::TermDomain(_) => Failure::BackendInvariant,
                            PreparationFailure::RootScratchAllocationFailure
                            | PreparationFailure::EncodeFenced => Failure::Allocation,
                        })?;
                    let commit = prepared.install().map_err(|_| Failure::Allocation)?;
                    let (built, _objects, _words, incident) = commit.into_parts();
                    drop(retained_zero_roots);
                    report_running_resident_stateless_build_retirement(
                        incident,
                        "yielding borrowed output",
                    );
                    Ok::<_, Failure>(built)
                },
            )
            .map_err(|_| Failure::RootInventory)??;
        self.task
            .interp
            .resident_yielding_build_result_partition(target)
            .publish(built);
        Ok(())
    }

    fn try_install_term_plan(
        &mut self,
        plan: PreparedTermBuildPlan,
        local_roots: &[dreamvm_error::YieldingRootId],
        target: dreamvm_error::YieldingBuildTarget,
        refresh_capacity: bool,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        let words = plan
            .complete_heap_words()
            .ok_or(dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
        self.task
            .interp
            .validate_resident_yielding_roots(local_roots)?;
        self.task
            .interp
            .prepare_resident_yielding_build_target(target)?;
        if refresh_capacity {
            // This destination retains the exact heap and resident throughout
            // consecutive checked builds. Other context operations invalidate
            // the interval, so no ambient heap hook or per-group scan is needed.
            dreamvm_term::refresh_young_alloc_occupancy(
                self.heap_scope
                    .collection_heap_words()
                    .contiguous_young_words(),
            );
        }
        if !dreamvm_gc::request_young_capacity(words) {
            return Ok(false);
        }
        let relocated = self.install_yielding_plan(plan, local_roots, target)?;
        if relocated {
            // Complete-root physical growth can also reclaim dead objects.
            // Its committed owner replaces the pre-build occupancy, while an
            // ordinary append advances only by this exact plan's new words.
            dreamvm_term::refresh_young_alloc_occupancy(
                self.heap_scope
                    .collection_heap_words()
                    .contiguous_young_words(),
            );
        } else {
            dreamvm_term::commit_young_alloc_words(words);
        }
        Ok(true)
    }

    fn install_return_owned_term_build(
        &mut self,
        value: OwnedTerm,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let mut values = Vec::new();
        values
            .try_reserve_exact(1)
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        values.push(value);
        self.install_return_owned_terms_build(values, plan)
    }

    fn install_return_owned_terms_build(
        &mut self,
        owned: Vec<OwnedTerm>,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        use dreamvm_gc::ProcessRegionOwnedTermTermBuildPreparationFailure as PreparationFailure;

        let mut owned = Some(owned);
        let mut plan = Some(plan);
        let result = (|| {
            let target = self.task.interp.prepare_resident_yielding_build_target(
                dreamvm_error::YieldingBuildTarget::Return,
            )?;
            let (x_extent, y_extent) = self.task.interp.suspended_execution_root_extents();
            let root_plan = RootCountPlan::running(
                self.resident.process(),
                &self.task.interp,
                x_extent,
                y_extent,
                self.task.parked_apply_task(),
            );
            let atom_table = self.resident.context.state.arc_atom_table();
            let built = self
                .resident
                .with_running_root_inventory(
                    self.task,
                    x_extent,
                    y_extent,
                    root_plan,
                    |term_lease, inventory| {
                        let mut retained_zero_roots = None;
                        let prepared = self.heap_scope.prepare_guarded_owned_term_term_build(
                            term_lease,
                            &mut owned,
                            &mut plan,
                            |atom: erly_symbols::Atom| atom_table.intern(atom.as_str()),
                            |admission| {
                                let inventory = inventory.admit(admission).map_err(|_| ())?;
                                let (roots, zero_roots) = inventory.into_process_region_install_parts();
                                retained_zero_roots = Some(zero_roots);
                                Ok::<_, ()>(roots)
                            },
                        );
                        let prepared = match prepared {
                            Ok(prepared) => prepared,
                            Err(PreparationFailure::Inventory(_)) => {
                                return Err(dreamvm_error::YieldingResumeFailure::RootInventory);
                            }
                            Err(PreparationFailure::Build(_)) => {
                                return Err(dreamvm_error::YieldingResumeFailure::Build);
                            }
                            Err(PreparationFailure::TermDomain(_)) => {
                                return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
                            }
                            Err(PreparationFailure::RootScratchAllocationFailure | PreparationFailure::EncodeFenced) => {
                                return Err(dreamvm_error::YieldingResumeFailure::Allocation);
                            }
                        };
                        let retained_zero_roots = retained_zero_roots
                            .ok_or(dreamvm_error::YieldingResumeFailure::RootInventory)?;
                        let (commit, originals, recipe) = match prepared.install_retaining_recipe() {
                            Ok(result) => result,
                            Err(failure) => {
                                owned = Some(failure.owned);
                                plan = Some(failure.plan);
                                return Err(dreamvm_error::YieldingResumeFailure::Allocation);
                            }
                        };
                        owned = Some(originals);
                        plan = Some(recipe);
                        let (built, _objects, _words, retirement_incident) = commit.into_parts();
                        drop(retained_zero_roots);
                        if retirement_incident {
                            tracing::error!(
                                target: "dreamvm_sched::yielding_bif",
                                "owned yielding return committed after contained owner retirement panic"
                            );
                        }
                        Ok(built)
                    },
                )
                .map_err(|_| dreamvm_error::YieldingResumeFailure::RootInventory)??;
            self.task
                .interp
                .resident_yielding_build_result_partition(target)
                .publish(built);
            Ok(())
        })();
        self.task.interp.retain_resident_code_mutation_retirement(
            dreamvm_interp::ResidentCodeMutationRetirement::OwnedBuildRecipe(
                owned.expect("yielding return retains original roles on every result"),
                plan.expect("yielding return retains its original recipe on every result"),
            ),
        );
        result
    }

    fn install_match_spec_diagnostic_bytes(
        &mut self,
        bytes: &[u8],
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        self.task
            .interp
            .publish_selected_match_spec_diagnostic_bytes(bytes)
    }

    fn install_return_root(
        &mut self,
        root: dreamvm_error::YieldingRootId,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let target = self
            .task
            .interp
            .prepare_resident_yielding_build_target(dreamvm_error::YieldingBuildTarget::Return)?;
        self.task.interp.validate_resident_yielding_roots(&[root])?;
        self.task
            .interp
            .publish_resident_yielding_return_root(target, root);
        Ok(())
    }

    fn install_badarg(&mut self) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        if self.task.interp.publish_resident_yielding_guard_failure()? {
            return Ok(());
        }
        if self.install_bif_exception("badarg", 3, None)? {
            return Ok(());
        }
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            debug_assert!(roots.is_empty());
            let reason = builder.atom(erly_symbols::Atom::known("badarg"))?;
            let roles = builder.tuple(&[reason])?;
            builder.select_result(roles)
        })
        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        self.install_exception_plan(
            plan,
            &[],
            dreamvm_error::ResidentExceptionInstallMetadata::yielding_badarg(),
        )
    }

    fn install_badopt(&mut self) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        if self.task.interp.publish_resident_yielding_guard_failure()? {
            return Ok(());
        }
        if self.install_bif_exception("badarg", 3, Some("badopt"))? {
            return Ok(());
        }
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            debug_assert!(roots.is_empty());
            let reason = builder.atom(erly_symbols::Atom::known("badarg"))?;
            let cause = builder.atom(erly_symbols::Atom::known("badopt"))?;
            let module = builder.atom(erly_symbols::Atom::known("erl_erts_errors"))?;
            let error_info = builder.ordered_atom_map(&[
                (erly_symbols::Atom::known("cause"), cause),
                (erly_symbols::Atom::known("module"), module),
            ])?;
            let roles = builder.tuple(&[reason, error_info])?;
            builder.select_result(roles)
        })
        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        self.install_exception_plan(
            plan,
            &[],
            dreamvm_error::ResidentExceptionInstallMetadata::yielding_badopt(),
        )
    }

    fn install_system_limit(&mut self) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        if self.task.interp.resident_yielding_is_call_trace()
            || self.task.interp.resident_yielding_is_match_spec_test()
        {
            return Err(dreamvm_error::YieldingResumeFailure::Build);
        }
        if self.task.interp.publish_resident_yielding_guard_failure()? {
            return Ok(());
        }
        if self.install_bif_exception("system_limit", 15, None)? {
            return Ok(());
        }
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            debug_assert!(roots.is_empty());
            let reason = builder.atom(erly_symbols::Atom::known("system_limit"))?;
            let roles = builder.tuple(&[reason])?;
            builder.select_result(roles)
        })
        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        self.install_exception_plan(
            plan,
            &[],
            dreamvm_error::ResidentExceptionInstallMetadata::yielding_error(),
        )
    }

    fn install_error_plan(
        &mut self,
        plan: PreparedTermBuildPlan,
        local_roots: &[dreamvm_error::YieldingRootId],
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        if self
            .task
            .interp
            .publish_selected_call_trace_yielding_exception()?
            || self
                .task
                .interp
                .publish_selected_match_spec_yielding_exception()?
        {
            return Ok(());
        }
        // `raise_error` selects the raw reason graph, not a tuple of
        // exception roles. Publish it whole into the single value role;
        // compound reasons must not be unpacked as the role envelope.
        let built = self.build_plan(plan, local_roots)?;
        let owner_nil = self.heap_scope.nil();
        let mut installed = [owner_nil; dreamvm_error::RESIDENT_EXCEPTION_TERM_CAPACITY];
        built.publish_into(&mut installed[0]);
        let exception = dreamvm_error::ResidentExceptionInstallMetadata::yielding_error()
            .finish_installed(installed, owner_nil);
        self.task.interp.install_resident_exception(exception);
        Ok(())
    }

    fn install_crypto_hash_nif_error(
        &mut self,
        kind: dreamvm_error::CryptoHashNifErrorKind,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        // One-shot and streaming failures share the same exact argument-root
        // and private-NIF identity check before any reason graph is built.
        let Some((bif, argument_roots)) = self.task.interp.resident_yielding_bif_origin() else {
            return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
        };
        let entry = self
            .task
            .interp
            .bif_table
            .as_deref()
            .and_then(|table| table.entry_view(bif))
            .ok_or(dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
        if entry.module != "crypto"
            || entry.function != kind.function()
            || entry.arity != kind.arity()
            || entry.visibility != dreamvm_bif_traits::BifVisibility::PrivateNif
            || entry.native_impl != "dreamvm-bif-crypto"
            || usize::try_from(entry.arity).ok() != Some(argument_roots.len())
        {
            return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
        }

        let mut arguments = Vec::new();
        arguments
            .try_reserve_exact(argument_roots.len())
            .map_err(|_| dreamvm_error::YieldingResumeFailure::Allocation)?;
        arguments.extend_from_slice(argument_roots);

        let arity = arguments.len();
        let plan = PreparedTermBuildPlan::build(arity, move |builder, roots| {
            let mut args = builder.nil()?;
            for ordinal in (0..arity).rev() {
                let argument = selected_existing_build_root(builder, roots, ordinal)?;
                args = builder.cons(argument, args)?;
            }
            let c_argument = builder.small(kind.c_argument())?;
            let c_file_name = selected_static_charlist(builder, "hash.c")?;
            let c_file_line = builder.small(kind.c_line())?;
            let details = builder.ordered_atom_map(&[
                (erly_symbols::Atom::known("c_file_line_num"), c_file_line),
                (erly_symbols::Atom::known("c_file_name"), c_file_name),
                (erly_symbols::Atom::known("c_function_arg_num"), c_argument),
            ])?;
            let reason_id = builder.atom(erly_symbols::Atom::known(kind.reason_id()))?;
            let message = selected_static_charlist(builder, kind.message())?;
            let reason = builder.tuple(&[reason_id, details, message])?;
            let module = builder.atom(erly_symbols::Atom::known("crypto"))?;
            let function = builder.atom(erly_symbols::Atom::known(kind.function()))?;
            let roles = builder.tuple(&[reason, module, function, args])?;
            builder.select_result(roles)
        })
        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        #[cfg(feature = "test-observability")]
        {
            TEST_SELECTED_CRYPTO_HASH_NIF_ERROR_ATTEMPTS
                .with(|attempts| attempts.set(attempts.get().saturating_add(1)));
            if take_test_selected_crypto_hash_nif_error_refusal() {
                return Err(dreamvm_error::YieldingResumeFailure::RootInventory);
            }
        }
        self.install_exception_plan(
            plan,
            &arguments,
            dreamvm_error::ResidentExceptionInstallMetadata::crypto_private_nif_error(false),
        )
    }

    fn install_inet_stats_function_clause(
        &mut self,
        tail: dreamvm_error::YieldingRootId,
        kind: dreamvm_error::InetStatsFunctionClauseKind,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let plan = self
            .task
            .interp
            .prepare_inet_stats_function_clause_plan(kind)?;
        let metadata = dreamvm_error::ResidentExceptionInstallMetadata::function_clause_with_captured_stacktrace();
        match kind {
            dreamvm_error::InetStatsFunctionClauseKind::Argument => {
                // The plan qualifier checks the exact inet:getstat/1,2 origin.
                // /1's default list occupies an existing inventoried root;
                // /2 retains the original Stats argument at that same boundary.
                let (_, arguments) = self
                    .task
                    .interp
                    .resident_yielding_bif_origin()
                    .ok_or(dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
                let socket = arguments
                    .first()
                    .ok_or(dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
                let roots = [*socket, tail];
                self.install_exception_plan(plan, &roots, metadata)
            }
            dreamvm_error::InetStatsFunctionClauseKind::ImproperTail { .. } => {
                self.install_exception_plan(plan, &[tail], metadata)
            }
        }
    }

    fn install_inet_options_function_clause(
        &mut self,
        tail: dreamvm_error::YieldingRootId,
        kind: dreamvm_error::InetOptionsFunctionClauseKind,
        encoded_arities: &[u8],
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let plan = self
            .task
            .interp
            .prepare_inet_options_function_clause_plan(kind, encoded_arities)?;
        let metadata = dreamvm_error::ResidentExceptionInstallMetadata::function_clause_with_captured_stacktrace();
        match kind {
            dreamvm_error::InetOptionsFunctionClauseKind::Argument => {
                let (_, arguments) = self
                    .task
                    .interp
                    .resident_yielding_bif_origin()
                    .ok_or(dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
                let socket = arguments
                    .first()
                    .ok_or(dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
                let roots = [*socket, tail];
                self.install_exception_plan(plan, &roots, metadata)
            }
            dreamvm_error::InetOptionsFunctionClauseKind::ImproperTail => {
                self.install_exception_plan(plan, &[tail], metadata)
            }
        }
    }

    fn install_memory_function_clause(
        &mut self,
        tail: dreamvm_error::YieldingRootId,
        record: dreamvm_error::YieldingMemoryRecord,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let plan = self
            .task
            .interp
            .prepare_memory_function_clause_plan(record)?;
        self.install_exception_plan(
            plan,
            &[tail],
            dreamvm_error::ResidentExceptionInstallMetadata::function_clause_with_captured_stacktrace(),
        )
    }

    fn install_length_badarg(
        &mut self,
        original: dreamvm_error::YieldingRootId,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        if self.task.interp.publish_resident_yielding_guard_failure()? {
            return Ok(());
        }
        let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
            let original = builder.existing(
                roots
                    .get(0)
                    .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
            )?;
            let nil = builder.nil()?;
            let args = builder.cons(original, nil)?;
            let reason = builder.atom(erly_symbols::Atom::known("badarg"))?;
            let module = builder.atom(erly_symbols::Atom::known("erlang"))?;
            let function = builder.atom(erly_symbols::Atom::known("length"))?;
            let key = builder.atom(erly_symbols::Atom::known("module"))?;
            let error_module = builder.atom(erly_symbols::Atom::known("erl_erts_errors"))?;
            let error_info = builder.singleton_map(key, error_module)?;
            let roles = builder.tuple(&[reason, module, function, args, error_info])?;
            builder.select_result(roles)
        })
        .map_err(|_| dreamvm_error::YieldingResumeFailure::Build)?;
        self.install_exception_plan(
            plan,
            &[original],
            dreamvm_error::ResidentExceptionInstallMetadata::bif_badarg_with_synthetic_frame(),
        )
    }
}
