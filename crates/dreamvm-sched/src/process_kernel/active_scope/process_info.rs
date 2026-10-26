//! Caller side of the non-signaling fixed-home process-info query.

use crate::process_info_probe::{PendingResidentProcessInfoProbe, ProcessInfoProbePhase};
use crate::process_kernel::*;
use dreamvm_node_substrate::process_info_probe::{ProcessInfoProbeRequest, ProcessInfoProbeResult};

impl ActiveBeamKernelResidentScope<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn prepare_running_process_info_probe(
        &mut self,
        task: &mut crate::Task,
        heap: &mut dreamvm_gc::ProcessTermScope<'_>,
        process_bifs: &dreamvm_bif_erlang::ProcessBifTable,
        call: dreamvm_interp::ResidentProcessBifCall,
        target: dreamvm_term::Pid,
        request: dreamvm_process::SelectedIntrospectRequest,
        item_reductions: u32,
    ) -> Result<RunningSelectedProcessBifSettlement, dreamvm_interp::ResidentStatelessBifFailure>
    {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        // Without cross-scheduler wiring this sole owner serves every local
        // target. Absence of that wiring is not a busy target or a signal fee.
        let home = self
            .context
            .state
            .coordination_owner_home(&target)
            .or_else(|| self.context.state.cross_sched_home().is_none().then_some(0));
        let Some(home) = home else {
            // The normal route distinguishes dead, remote and moving owners.
            return self.settle_running_signaled_process_info(
                task,
                heap,
                process_bifs,
                call,
                target,
                request,
                false,
            );
        };
        let parsed = task
            .interp
            .parse_direct_process_info_request(heap, &call, &request)?;
        if !parsed.pins.is_empty() || parsed.debugger.is_some() {
            return Err(Failure::Dispatch);
        }
        let mut keys = Vec::new();
        keys.try_reserve_exact(parsed.keys.len())
            .map_err(|_| Failure::HolderAllocation)?;
        for key in parsed.keys {
            let dreamvm_interp::SelectedIntrospectParsedKey::Atom(key) = key else {
                return Err(Failure::Dispatch);
            };
            keys.push(key);
        }
        task.pending_resident_materialization
            .try_admit()
            .map_err(|_| Failure::HolderAllocation)?;
        let resume_ip = task.interp.direct_process_bif_source_ip(&call)?;
        let completion = dreamvm_node_substrate::ResidentHostEffects::bind(
            self.classic_datagram_home()
                .expect("the original caller retains its ingress")
                .clone(),
            self.process().pid.clone(),
            self.schedule_directory_generation(),
        );
        let source = ProcessInfoProbeRequest {
            target: target.clone(),
            resume_ip,
            keys,
            list_form: parsed.list_form,
            omit_absent_registered_name: parsed.omit_absent_registered_name,
            completion: Some(completion),
        };
        Ok(RunningSelectedProcessBifSettlement::ProcessInfoProbe(
            PendingResidentProcessInfoProbe {
                call: Some(call),
                target,
                request: Some(request),
                item_reductions,
                resume_ip,
                home,
                phase: ProcessInfoProbePhase::Admission(source),
            },
        ))
    }

    /// Install the frozen answer once. A destination refusal retains both its
    /// original snapshot and the caller's unspent, clamped item receipt.
    pub(crate) fn settle_running_process_info_probe(
        &mut self,
        task: &mut crate::Task,
        heap: &mut dreamvm_gc::ProcessTermScope<'_>,
        process_bifs: &dreamvm_bif_erlang::ProcessBifTable,
        pending: &mut PendingResidentProcessInfoProbe,
    ) -> Result<
        Option<RunningSelectedProcessBifSettlement>,
        dreamvm_interp::ResidentStatelessBifFailure,
    > {
        use dreamvm_interp::ResidentStatelessBifFailure as Failure;
        if !pending.validates(&task.interp) {
            return Err(Failure::Dispatch);
        }
        let ProcessInfoProbePhase::Completed(completion) = &mut pending.phase else {
            return Ok(None);
        };
        match &mut completion.result {
            ProcessInfoProbeResult::NeedSignal => {
                // Preserve the original no-force flag at missing-target cleanup.
                // This is the exact preexisting signal path and cannot re-probe.
                self.settle_running_signaled_process_info(
                    task,
                    heap,
                    process_bifs,
                    pending.call.take().expect("original call"),
                    pending.target.clone(),
                    pending.request.take().expect("original request"),
                    false,
                )
                .map(Some)
            }
            ProcessInfoProbeResult::Ready {
                owned,
                plan,
                work_reductions,
                retirement_incident,
            } => {
                #[cfg(feature = "test-observability")]
                if TEST_PROCESS_INFO_PROBE_INSTALL_REFUSAL.replace(false) {
                    return Err(Failure::HolderAllocation);
                }
                // A completion or complete Task flight carries inert custody.
                // Restore only for this caller loan, then conserve the same
                // recipe before propagating any installation refusal.
                let mut local_plan = plan
                    .take()
                    .map(dreamvm_term::PreparedTermBuildPlanTransfer::restore);
                let built =
                    self.build_running_retained_owned_plan(task, heap, owned, &mut local_plan);
                *plan = local_plan.map(dreamvm_term::PreparedTermBuildPlan::into_transfer);
                let built = built?;
                let allowance = u32::try_from(task.interp.fcalls.max(0)).unwrap_or(u32::MAX);
                let debit = work_reductions.map_or(0, |work| {
                    pending.item_reductions.saturating_add(work).min(allowance)
                });
                let call = pending
                    .call
                    .take()
                    .expect("the original return owns its call");
                let tail_return = call.heavy_tail_return_reductions(process_bifs);
                task.interp.charge_resident_yielding_reductions(debit);
                task.interp
                    .finish_direct_process_bif_return_build(call, built.built)?;
                task.interp.charge_resident_yielding_reductions(tail_return);
                report_running_resident_stateless_build_retirement(
                    *retirement_incident || built.retirement_incident,
                    "process-info-probe",
                );
                *retirement_incident = false;
                Ok(Some(RunningSelectedProcessBifSettlement::Continue))
            }
        }
    }
}

#[cfg(feature = "test-observability")]
thread_local! {
    static TEST_PROCESS_INFO_PROBE_INSTALL_REFUSAL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(feature = "test-observability")]
impl ProcessKernel {
    pub(crate) fn test_refuse_process_info_probe_install_once() {
        assert!(!TEST_PROCESS_INFO_PROBE_INSTALL_REFUSAL.replace(true));
    }
}
