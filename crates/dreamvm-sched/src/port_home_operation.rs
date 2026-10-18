//! Original caller custody while its selected Port operation serves another home.

use dreamvm_node_substrate::selected_port_home::{
    SelectedPortHomeCompletion, SelectedPortHomeRequest,
};

#[allow(
    clippy::large_enum_variant,
    reason = "the already admitted purpose retains its exact refused source without another allocation"
)]
pub(crate) enum PortHomePhase {
    /// No effect was accepted. Lane refusal retains this exact original source.
    Admission(SelectedPortHomeRequest),
    /// The original owner lane has sole input custody. No result cell is shared.
    Running,
    /// The original lane's sole result, never a request for effect replay.
    Completed(SelectedPortHomeCompletion),
    /// Same original unsent command waits under its existing native trap.
    BusyCommand(SelectedPortHomeRequest),
    /// Resume installation failed; original sources retire only postlease.
    BusyCommandFailed(SelectedPortHomeRequest),
    /// Terminal has consumed the original call, or its caller withdrew it.
    Withdrawn,
}

pub(crate) struct PortHomeBangCaller {
    pub(crate) request: Option<dreamvm_interp::SelectedSendRequest>,
    pub(crate) containment: Option<crate::process_kernel::PreparedRunningProcessBifContainment>,
    pub(crate) sources: [Option<dreamvm_term::OwnedTerm>; 2],
    pub(crate) resume_ip: usize,
}

pub(crate) struct PortHomeDemonitorQualifier {
    pub(crate) generation: dreamvm_process::DirectoryGeneration,
    pub(crate) reference: dreamvm_term::Ref,
    pub(crate) options: dreamvm_port::ResidentPortDemonitorOptions,
}

/// Caller-side facts from this one link request, not a Port link registry.
pub(crate) struct PortHomeLinkCaller {
    pub(crate) live_at_admission: bool,
    pub(crate) exit_consumed: bool,
}

pub(crate) struct PendingResidentPortHome {
    pub(crate) port: dreamvm_term::Port,
    pub(crate) home: usize,
    pub(crate) request: Option<dreamvm_interp::ResidentPortSettlementRequest>,
    pub(crate) bang: Option<PortHomeBangCaller>,
    pub(crate) phase: PortHomePhase,
    pub(crate) demonitor_ack: Option<PortHomeDemonitorQualifier>,
    pub(crate) link_trace: Option<crate::process_kernel::PreparedSelectedRelationshipTrace>,
    pub(crate) link: Option<PortHomeLinkCaller>,
}

impl PendingResidentPortHome {
    pub(crate) fn has_request(&self) -> bool {
        self.request.is_some()
            || self
                .bang
                .as_ref()
                .is_some_and(|bang| bang.request.is_some())
    }

    pub(crate) fn validates(
        &self,
        interp: &dreamvm_interp::ProcessImpl<crate::LatencyPolicy>,
    ) -> bool {
        let resume_ip = if let Some(bang) = &self.bang {
            let Some(request) = &bang.request else {
                return false;
            };
            if interp.ip != bang.resume_ip || interp.selected_send_message_word(request).is_err() {
                return false;
            }
            bang.resume_ip
        } else {
            let Some(request) = &self.request else {
                return false;
            };
            if interp.ip != request.resume_ip() || interp.direct_port_source_ready(request).is_err()
            {
                return false;
            }
            request.resume_ip()
        };
        match &self.phase {
            PortHomePhase::Admission(source)
            | PortHomePhase::BusyCommand(source)
            | PortHomePhase::BusyCommandFailed(source) => {
                source.resume_ip == resume_ip && source.port == self.port
            }
            PortHomePhase::Running => true,
            PortHomePhase::Completed(result) => {
                result.resume_ip == resume_ip && result.port == self.port
            }
            PortHomePhase::Withdrawn => false,
        }
    }

    // Freshness comes from the sole pending-trap owner: Ready removes that
    // future and synchronously settles this retained phase before another
    // command can run. IP is only a crosscheck, not a request identity.
    pub(crate) fn finish_busy_command(
        &mut self,
        request: dreamvm_error::BusyPortCommandResumeRequest,
        failed: bool,
    ) -> bool {
        if self.bang.is_some()
            || self
                .request
                .as_ref()
                .is_none_or(|original| original.resume_ip() != request.resume_ip())
        {
            return false;
        }
        let phase = std::mem::replace(&mut self.phase, PortHomePhase::Running);
        match phase {
            PortHomePhase::BusyCommand(source) => {
                self.phase = if failed {
                    PortHomePhase::BusyCommandFailed(source)
                } else {
                    PortHomePhase::Admission(source)
                };
                true
            }
            phase => {
                self.phase = phase;
                false
            }
        }
    }

    /// Withdraw only outside every original resident, heap and table loan.
    /// Withdrawal retires an unqueued input or a returned result. The accepted
    /// Home input has independent signal custody and is never undone.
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
        match std::mem::replace(&mut self.phase, PortHomePhase::Withdrawn) {
            PortHomePhase::Admission(source)
            | PortHomePhase::BusyCommand(source)
            | PortHomePhase::BusyCommandFailed(source) => retire!(source.retire()),
            PortHomePhase::Completed(result) => retire!(result.retire()),
            PortHomePhase::Running | PortHomePhase::Withdrawn => {}
        }
        if let Some(request) = self.request.take() {
            retire!(request.retire());
        }
        if let Some(mut bang) = self.bang.take() {
            let _ = bang.request.take();
            retire!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(bang.containment.take())
            )));
            for source in &mut bang.sources {
                retire!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || drop(source.take())
                )));
            }
        }
        if let Some(trace) = self.link_trace.take() {
            retire!(trace.retire());
        }
        first.map_or(Ok(()), Err)
    }
}

pub(crate) struct PortHomeBangCallerFlight {
    request: Option<dreamvm_interp::SelectedSendRequest>,
    containment: Option<crate::process_kernel::PreparedRunningProcessBifContainmentFlight>,
    sources: [Option<dreamvm_term::OwnedTerm>; 2],
    resume_ip: usize,
}
pub(crate) struct PendingResidentPortHomeFlight {
    port: dreamvm_term::Port,
    home: usize,
    request: Option<dreamvm_interp::ResidentPortSettlementRequestTransfer>,
    bang: Option<PortHomeBangCallerFlight>,
    phase: PortHomePhase,
    demonitor_ack: Option<PortHomeDemonitorQualifier>,
    link_trace: Option<crate::process_kernel::PreparedSelectedRelationshipTrace>,
    link: Option<PortHomeLinkCaller>,
}
impl PendingResidentPortHome {
    pub(crate) fn into_owner_transfer(
        self,
        forward: Option<crate::process_kernel::MaterializationContainmentForward>,
        inverse: &mut Option<crate::process_kernel::MaterializationContainmentInverse>,
    ) -> PendingResidentPortHomeFlight {
        let Self {
            port,
            home,
            request,
            bang,
            phase,
            demonitor_ack,
            link_trace,
            link,
        } = self;
        let request =
            request.map(dreamvm_interp::ResidentPortSettlementRequest::into_owner_transfer);
        let bang = bang.map(|original| PortHomeBangCallerFlight {
            request: original.request,
            containment: crate::process_kernel::transfer_single_containment(
                original.containment,
                forward,
                inverse,
            ),
            sources: original.sources,
            resume_ip: original.resume_ip,
        });
        PendingResidentPortHomeFlight {
            port,
            home,
            request,
            bang,
            phase,
            demonitor_ack,
            link_trace,
            link,
        }
    }
}
impl PendingResidentPortHomeFlight {
    pub(crate) fn restore(
        self,
        inverse: Option<crate::process_kernel::MaterializationContainmentInverse>,
    ) -> PendingResidentPortHome {
        let Self {
            port,
            home,
            request,
            bang,
            phase,
            demonitor_ack,
            link_trace,
            link,
        } = self;
        let request = request.map(dreamvm_interp::ResidentPortSettlementRequestTransfer::restore);
        let bang = bang.map(|flight| PortHomeBangCaller {
            request: flight.request,
            containment: crate::process_kernel::restore_single_containment(
                flight.containment,
                inverse,
            ),
            sources: flight.sources,
            resume_ip: flight.resume_ip,
        });
        PendingResidentPortHome {
            port,
            home,
            request,
            bang,
            phase,
            demonitor_ack,
            link_trace,
            link,
        }
    }
}

impl PendingResidentPortHomeFlight {
    pub(crate) fn visit_pending_reservations(
        &self,
        visitor: &mut impl FnMut(
            crate::resident_store::PreparedPendingResident,
        ) -> Result<(), crate::resident_store::ResidentSeatError>,
    ) -> Result<(), crate::resident_store::ResidentSeatError> {
        if let Some(value) = self
            .bang
            .as_ref()
            .and_then(|bang| bang.containment.as_ref())
        {
            value.visit_pending_reservations(visitor)?;
        }
        Ok(())
    }
}
impl PendingResidentPortHome {
    pub(crate) fn apply_pending_reservations(
        &mut self,
        visitor: &mut impl FnMut(&mut crate::resident_store::PreparedPendingResident),
    ) {
        if let Some(value) = self
            .bang
            .as_mut()
            .and_then(|bang| bang.containment.as_mut())
        {
            value.apply_pending_reservations(visitor);
        }
    }
}

impl PendingResidentPortHome {
    pub(crate) fn prepare_containment_forward(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        Option<crate::process_kernel::MaterializationContainmentForward>,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        crate::process_kernel::prepare_single_containment_transfer(
            self.bang
                .as_ref()
                .and_then(|bang| bang.containment.as_ref()),
            scope,
            lease,
        )
    }
}
impl PendingResidentPortHomeFlight {
    pub(crate) fn prepare_containment_inverse(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        Option<crate::process_kernel::MaterializationContainmentInverse>,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        crate::process_kernel::prepare_single_containment_restore(
            self.bang
                .as_ref()
                .and_then(|bang| bang.containment.as_ref()),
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
            self.bang
                .as_ref()
                .and_then(|bang| bang.containment.as_ref()),
            scope,
            lease,
        )
    }
}

impl PendingResidentPortHomeFlight {
    pub(crate) fn visit_nested_terminal_reservations(
        &self,
        visitor: &mut impl FnMut(
            crate::resident_store::PreparedPendingResident,
            crate::process_kernel::PendingReservationProvenance<'_>,
        ) -> Result<(), crate::resident_store::ResidentSeatError>,
    ) -> Result<(), crate::resident_store::ResidentSeatError> {
        if let Some(value) = self
            .bang
            .as_ref()
            .and_then(|bang| bang.containment.as_ref())
        {
            value.visit_nested_terminal_reservations(visitor)?;
        }
        Ok(())
    }
}
impl PendingResidentPortHome {
    pub(crate) fn apply_nested_terminal_reservations(
        &mut self,
        visitor: &mut impl FnMut(&mut crate::resident_store::PreparedPendingResident),
    ) {
        if let Some(value) = self
            .bang
            .as_mut()
            .and_then(|bang| bang.containment.as_mut())
        {
            value.apply_nested_terminal_reservations(visitor);
        }
    }
}
