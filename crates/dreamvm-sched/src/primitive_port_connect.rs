//! Original primitive connect request and target-ordered completion.

use dreamvm_resources::inet_control::{
    SelectedPrimitivePortConnectGrant, SelectedPrimitivePortConnectOutcome,
    SelectedPrimitivePortConnectWait,
};

#[allow(
    clippy::large_enum_variant,
    reason = "the admitted move-only source stays inline without a new fallible allocation"
)]
pub(crate) enum PrimitiveConnectCall {
    Bif(Option<dreamvm_interp::ResidentPortSettlementRequest>),
    Bang {
        request: Option<dreamvm_interp::SelectedSendRequest>,
        containment: Option<crate::process_kernel::PreparedRunningProcessBifContainment>,
        sources: [Option<dreamvm_term::OwnedTerm>; 2],
    },
}

pub(crate) enum PrimitiveConnectPhase {
    Admission {
        grant: Option<SelectedPrimitivePortConnectGrant>,
        wait: Option<SelectedPrimitivePortConnectWait>,
    },
    Running,
    Completed(SelectedPrimitivePortConnectOutcome),
    Published(Option<Box<dyn std::any::Any + Send>>),
}

pub(crate) struct PendingResidentPrimitivePortConnect {
    pub(crate) call: PrimitiveConnectCall,
    pub(crate) prepared: Option<dreamvm_port::PreparedPortConnect>,
    pub(crate) phase: PrimitiveConnectPhase,
    pub(crate) resume_ip: usize,
    pub(crate) worker: Option<tokio::task::JoinHandle<()>>,
    pub(crate) runtime: tokio::runtime::Handle,
    pub(crate) incident: Option<Box<dyn std::any::Any + Send>>,
}

impl PendingResidentPrimitivePortConnect {
    pub(crate) fn new(
        call: PrimitiveConnectCall,
        prepared: dreamvm_port::PreparedPortConnect,
        resume_ip: usize,
        runtime: tokio::runtime::Handle,
    ) -> Self {
        Self {
            call,
            prepared: Some(prepared),
            resume_ip,
            phase: PrimitiveConnectPhase::Admission {
                grant: None,
                wait: None,
            },
            worker: None,
            runtime,
            incident: None,
        }
    }

    pub(crate) fn validates(
        &self,
        interp: &dreamvm_interp::ProcessImpl<crate::LatencyPolicy>,
    ) -> bool {
        if matches!(self.phase, PrimitiveConnectPhase::Published(_)) {
            return true;
        }
        if interp.ip != self.resume_ip {
            return false;
        }
        match &self.call {
            PrimitiveConnectCall::Bif(Some(request)) => {
                interp.direct_port_source_ready(request).is_ok()
            }
            PrimitiveConnectCall::Bang {
                request: Some(request),
                ..
            } => interp.selected_send_message_word(request).is_ok(),
            _ => false,
        }
    }

    pub(crate) fn start_wait(
        &mut self,
        wait: SelectedPrimitivePortConnectWait,
        effects: dreamvm_node_substrate::ResidentHostEffects,
        handle: &tokio::runtime::Handle,
    ) {
        let resume_ip = self.resume_ip;
        let port = self
            .prepared
            .as_ref()
            .expect("one original connect token")
            .port()
            .clone();
        self.worker = Some(handle.spawn(async move {
            let outcome = wait.await;
            let completion =
                dreamvm_node_substrate::ResidentHostOp::PrimitivePortConnectCompleted {
                    resume_ip,
                    port,
                    outcome,
                };
            if let Err(rejected) = effects.send_recovering(completion) {
                rejected.into_op().reject_process_gone();
            }
        }));
        self.phase = PrimitiveConnectPhase::Running;
    }

    /// No request or immutable callback source leaves an ordinary owner until
    /// all resident/table loans have ended. Attempt each source independently.
    pub(crate) fn retire_after_lease(mut self) -> std::thread::Result<()> {
        let mut first = self.incident.take();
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
        if let Some(worker) = self.worker.take() {
            worker.abort();
            retire!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(worker)
            )));
        }
        match std::mem::replace(&mut self.phase, PrimitiveConnectPhase::Published(None)) {
            PrimitiveConnectPhase::Admission { grant, wait } => {
                retire!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || drop(grant)
                )));
                retire!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || drop(wait)
                )));
            }
            PrimitiveConnectPhase::Completed(outcome) => retire!(outcome.retire()),
            PrimitiveConnectPhase::Published(incident) => {
                if let Some(incident) = incident {
                    if first.is_none() {
                        first = Some(incident);
                    } else {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
            }
            PrimitiveConnectPhase::Running => {}
        }
        match &mut self.call {
            PrimitiveConnectCall::Bif(request) => {
                if let Some(request) = request.take() {
                    retire!(request.retire());
                }
            }
            PrimitiveConnectCall::Bang {
                request,
                containment,
                sources,
            } => {
                let _ = request.take();
                retire!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || drop(containment.take())
                )));
                for source in sources {
                    retire!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                        || drop(source.take())
                    )));
                }
            }
        }
        retire!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(self.prepared.take())
        )));
        first.map_or(Ok(()), Err)
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "the flight moves original call custody without a new fallible allocation"
)]
pub(crate) enum PrimitiveConnectCallFlight {
    Bif(Option<dreamvm_interp::ResidentPortSettlementRequestTransfer>),
    Bang {
        request: Option<dreamvm_interp::SelectedSendRequest>,
        containment: Option<crate::process_kernel::PreparedRunningProcessBifContainmentFlight>,
        sources: [Option<dreamvm_term::OwnedTerm>; 2],
    },
}
impl PrimitiveConnectCall {
    fn into_owner_transfer(
        self,
        forward: Option<crate::process_kernel::MaterializationContainmentForward>,
        inverse: &mut Option<crate::process_kernel::MaterializationContainmentInverse>,
    ) -> PrimitiveConnectCallFlight {
        match self {
            Self::Bif(request) => PrimitiveConnectCallFlight::Bif(
                request.map(dreamvm_interp::ResidentPortSettlementRequest::into_owner_transfer),
            ),
            Self::Bang {
                request,
                containment,
                sources,
            } => PrimitiveConnectCallFlight::Bang {
                request,
                containment: crate::process_kernel::transfer_single_containment(
                    containment,
                    forward,
                    inverse,
                ),
                sources,
            },
        }
    }
}
impl PrimitiveConnectCallFlight {
    fn restore(
        self,
        inverse: Option<crate::process_kernel::MaterializationContainmentInverse>,
    ) -> PrimitiveConnectCall {
        match self {
            Self::Bif(request) => PrimitiveConnectCall::Bif(
                request.map(dreamvm_interp::ResidentPortSettlementRequestTransfer::restore),
            ),
            Self::Bang {
                request,
                containment,
                sources,
            } => PrimitiveConnectCall::Bang {
                request,
                containment: crate::process_kernel::restore_single_containment(
                    containment,
                    inverse,
                ),
                sources,
            },
        }
    }
}

pub(crate) struct PendingResidentPrimitivePortConnectFlight {
    call: PrimitiveConnectCallFlight,
    prepared: Option<dreamvm_port::PreparedPortConnect>,
    phase: PrimitiveConnectPhase,
    resume_ip: usize,
    worker: Option<tokio::task::JoinHandle<()>>,
    runtime: tokio::runtime::Handle,
    incident: Option<Box<dyn std::any::Any + Send>>,
}
impl PendingResidentPrimitivePortConnect {
    pub(crate) fn into_owner_transfer(
        self,
        forward: Option<crate::process_kernel::MaterializationContainmentForward>,
        inverse: &mut Option<crate::process_kernel::MaterializationContainmentInverse>,
    ) -> PendingResidentPrimitivePortConnectFlight {
        let Self {
            call,
            prepared,
            phase,
            resume_ip,
            worker,
            runtime,
            incident,
        } = self;
        let call = call.into_owner_transfer(forward, inverse);
        PendingResidentPrimitivePortConnectFlight {
            call,
            prepared,
            phase,
            resume_ip,
            worker,
            runtime,
            incident,
        }
    }
}
impl PendingResidentPrimitivePortConnectFlight {
    pub(crate) fn restore(
        self,
        inverse: Option<crate::process_kernel::MaterializationContainmentInverse>,
    ) -> PendingResidentPrimitivePortConnect {
        let Self {
            call,
            prepared,
            phase,
            resume_ip,
            worker,
            runtime,
            incident,
        } = self;
        let call = call.restore(inverse);
        PendingResidentPrimitivePortConnect {
            call,
            prepared,
            phase,
            resume_ip,
            worker,
            runtime,
            incident,
        }
    }
}

impl PendingResidentPrimitivePortConnectFlight {
    #[cfg(test)]
    pub(crate) fn visit_pending_reservations(
        &self,
        visitor: &mut impl FnMut(
            crate::resident_store::PreparedPendingResident,
        ) -> Result<(), crate::resident_store::ResidentSeatError>,
    ) -> Result<(), crate::resident_store::ResidentSeatError> {
        if let PrimitiveConnectCallFlight::Bang {
            containment: Some(value),
            ..
        } = &self.call
        {
            value.visit_pending_reservations(visitor)?;
        }
        Ok(())
    }
}
impl PendingResidentPrimitivePortConnect {
    #[cfg(test)]
    pub(crate) fn apply_pending_reservations(
        &mut self,
        visitor: &mut impl FnMut(&mut crate::resident_store::PreparedPendingResident),
    ) {
        if let PrimitiveConnectCall::Bang {
            containment: Some(value),
            ..
        } = &mut self.call
        {
            value.apply_pending_reservations(visitor);
        }
    }
}

impl PendingResidentPrimitivePortConnect {
    pub(crate) fn prepare_containment_forward(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        Option<crate::process_kernel::MaterializationContainmentForward>,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        crate::process_kernel::prepare_single_containment_transfer(
            match &self.call {
                PrimitiveConnectCall::Bang { containment, .. } => containment.as_ref(),
                _ => None,
            },
            scope,
            lease,
        )
    }
}
impl PendingResidentPrimitivePortConnectFlight {
    pub(crate) fn prepare_containment_inverse(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        Option<crate::process_kernel::MaterializationContainmentInverse>,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        crate::process_kernel::prepare_single_containment_restore(
            match &self.call {
                PrimitiveConnectCallFlight::Bang { containment, .. } => containment.as_ref(),
                _ => None,
            },
            scope,
            lease,
        )
    }
    pub(crate) fn validate_containment_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        crate::process_kernel::validate_single_containment_restore(
            match &self.call {
                PrimitiveConnectCallFlight::Bang { containment, .. } => containment.as_ref(),
                _ => None,
            },
            scope,
            lease,
        )
    }
}

impl PendingResidentPrimitivePortConnectFlight {
    #[cfg(test)]
    pub(crate) fn visit_nested_terminal_reservations(
        &self,
        visitor: &mut impl FnMut(
            crate::resident_store::PreparedPendingResident,
            crate::process_kernel::PendingReservationProvenance<'_>,
        ) -> Result<(), crate::resident_store::ResidentSeatError>,
    ) -> Result<(), crate::resident_store::ResidentSeatError> {
        if let Some(value) = match &self.call {
            PrimitiveConnectCallFlight::Bang { containment, .. } => containment.as_ref(),
            _ => None,
        } {
            value.visit_nested_terminal_reservations(visitor)?;
        }
        Ok(())
    }
}
impl PendingResidentPrimitivePortConnect {
    #[cfg(test)]
    pub(crate) fn apply_nested_terminal_reservations(
        &mut self,
        visitor: &mut impl FnMut(&mut crate::resident_store::PreparedPendingResident),
    ) {
        if let Some(value) = match &mut self.call {
            PrimitiveConnectCall::Bang { containment, .. } => containment.as_mut(),
            _ => None,
        } {
            value.apply_nested_terminal_reservations(visitor);
        }
    }
}
