//! Original caller custody while its selected Port operation serves another home.

use dreamvm_node_substrate::selected_port_home::{
    SelectedPortHomeCompletion, SelectedPortHomeRequest,
};

pub(crate) enum PortHomePhase {
    /// No effect was accepted. Lane refusal retains this exact original source.
    Admission(SelectedPortHomeRequest),
    /// The original owner lane has sole input custody. No result cell is shared.
    Running,
    /// The original lane's sole result, never a request for effect replay.
    Completed(SelectedPortHomeCompletion),
    /// Terminal has consumed the original call, or cancellation withdrew it.
    Withdrawn,
}

pub(crate) struct PendingResidentPortHome {
    pub(crate) port: dreamvm_term::Port,
    pub(crate) request: Option<dreamvm_interp::ResidentPortSettlementRequest>,
    pub(crate) phase: PortHomePhase,
    pub(crate) cancellation: Option<dreamvm_resources::cancel::CancelOnDrop>,
}

impl PendingResidentPortHome {
    pub(crate) fn validates(
        &self,
        interp: &dreamvm_interp::ProcessImpl<crate::LatencyPolicy>,
    ) -> bool {
        let Some(request) = &self.request else {
            return false;
        };
        if interp.ip != request.resume_ip() || interp.direct_port_source_ready(request).is_err() {
            return false;
        }
        match &self.phase {
            PortHomePhase::Admission(source) => {
                source.resume_ip == request.resume_ip() && source.port == self.port
            }
            PortHomePhase::Running => true,
            PortHomePhase::Completed(result) => {
                result.resume_ip == request.resume_ip() && result.port == self.port
            }
            PortHomePhase::Withdrawn => false,
        }
    }

    /// Withdraw only outside every original resident, heap and table loan.
    /// Cancellation prevents a not-yet-accepted target effect; an already
    /// accepted callback owns its ordinary completion and is not undone.
    pub(crate) fn retire_after_lease(mut self) -> std::thread::Result<()> {
        let mut first = None;
        macro_rules! retire {
            ($work:expr) => {
                if let Err(incident) = $work {
                    if first.is_none() {
                        first = Some(incident);
                    } else {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
            };
        }
        if let Some(cancel) = self.cancellation.take() {
            retire!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(cancel)
            )));
        }
        match std::mem::replace(&mut self.phase, PortHomePhase::Withdrawn) {
            PortHomePhase::Admission(source) => retire!(source.retire()),
            PortHomePhase::Completed(result) => retire!(result.retire()),
            PortHomePhase::Running | PortHomePhase::Withdrawn => {}
        }
        if let Some(request) = self.request.take() {
            retire!(request.retire());
        }
        first.map_or(Ok(()), Err)
    }
}
