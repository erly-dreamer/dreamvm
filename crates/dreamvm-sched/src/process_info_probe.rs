//! Original call custody for a private process-info owner query.

use dreamvm_node_substrate::process_info_probe::{
    ProcessInfoProbeCompletion, ProcessInfoProbeRequest,
};

pub(crate) enum ProcessInfoProbePhase {
    Admission(ProcessInfoProbeRequest),
    Running,
    Completed(ProcessInfoProbeCompletion),
}

/// Source words stay in the interpreter's original call inventory. This holder
/// carries its validated call token and a source-free owner query or detached
/// reply. It grants no target authority and owns no BEAM trap or receive wait.
pub(crate) struct PendingResidentProcessInfoProbe {
    pub(crate) call: Option<dreamvm_interp::ResidentProcessBifCall>,
    pub(crate) target: dreamvm_term::Pid,
    pub(crate) request: Option<dreamvm_process::SelectedIntrospectRequest>,
    pub(crate) item_reductions: u32,
    pub(crate) resume_ip: usize,
    pub(crate) home: usize,
    pub(crate) phase: ProcessInfoProbePhase,
}

impl PendingResidentProcessInfoProbe {
    pub(crate) fn validates(&self, interp: &dreamvm_interp::ProcessImpl) -> bool {
        self.call.as_ref().is_some_and(|call| {
            interp
                .direct_process_bif_source_ip(call)
                .is_ok_and(|ip| ip == self.resume_ip)
        }) && interp.ip == self.resume_ip
    }

    pub(crate) fn retire(self) -> std::thread::Result<()> {
        // Retire the detached reply independently of the original token and
        // metadata so an owner destructor incident cannot skip either source.
        let Self {
            phase,
            call,
            request,
            ..
        } = self;
        let mut first = None;
        let result = match phase {
            ProcessInfoProbePhase::Completed(completion) => completion.retire(),
            phase => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(phase))),
        };
        crate::process_kernel::retain_first_panic(result, &mut first);
        crate::process_kernel::retain_first_panic(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop((call, request)))),
            &mut first,
        );
        first.map_or(Ok(()), Err)
    }

    pub(crate) fn into_owner_transfer(self) -> PendingResidentProcessInfoProbeFlight {
        PendingResidentProcessInfoProbeFlight {
            call: self
                .call
                .map(dreamvm_interp::ResidentProcessBifCall::into_owner_transfer),
            target: self.target,
            request: self.request,
            item_reductions: self.item_reductions,
            resume_ip: self.resume_ip,
            home: self.home,
            phase: self.phase,
        }
    }
}

pub(crate) struct PendingResidentProcessInfoProbeFlight {
    call: Option<dreamvm_interp::ResidentProcessBifCallTransfer>,
    target: dreamvm_term::Pid,
    request: Option<dreamvm_process::SelectedIntrospectRequest>,
    item_reductions: u32,
    resume_ip: usize,
    home: usize,
    phase: ProcessInfoProbePhase,
}

impl PendingResidentProcessInfoProbeFlight {
    pub(crate) fn restore(self) -> PendingResidentProcessInfoProbe {
        PendingResidentProcessInfoProbe {
            call: self
                .call
                .map(dreamvm_interp::ResidentProcessBifCallTransfer::restore),
            target: self.target,
            request: self.request,
            item_reductions: self.item_reductions,
            resume_ip: self.resume_ip,
            home: self.home,
            phase: self.phase,
        }
    }
}
