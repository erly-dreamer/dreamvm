//! Flight twins for pending trace, spawn and containment custody: two-phase transfer and restore.

use crate::process_kernel::*;

#[cfg(feature = "beam")]
pub(crate) struct PendingSelectedRootlessTraceFlight {
    lifecycle: Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
    cohorts: [Option<PreparedSelectedRelationshipTrace>; 3],
    next: usize,
    complete: bool,
    relationship: Option<PreparedSelectedCallerRelationship>,
    relationship_call: Option<dreamvm_interp::ResidentProcessBifCallTransfer>,
    relationship_result: Option<dreamvm_term::AtomIndex>,
    relationship_settled: bool,
    relationship_revoked: bool,
    route_sources: Vec<dreamvm_trace::registry::SelectedProcTraceRoute>,
    retired: bool,
    terminal_incident: Option<crate::host_attachment::HostPanic>,
    port_birth: Option<dreamvm_trace::registry::PreparedSelectedPortTraceBirth>,
    port_call: Option<dreamvm_interp::ResidentPortSettlementRequestTransfer>,
    port_trace_phase: SelectedPortBirthTracePhase,
    port_start: Option<PendingSelectedPortStartFlight>,
    start_exit: Vec<PreparedPortExitEndpoint>,
}

#[cfg(feature = "beam")]
impl PendingSelectedRootlessTrace {
    pub(crate) fn into_owner_transfer(self) -> PendingSelectedRootlessTraceFlight {
        let Self {
            lifecycle,
            cohorts,
            next,
            complete,
            relationship,
            relationship_call,
            relationship_result,
            relationship_settled,
            relationship_revoked,
            route_sources,
            retired,
            terminal_incident,
            port_birth,
            port_call,
            port_trace_phase,
            port_start,
            start_exit,
        } = self;
        let relationship_call =
            relationship_call.map(dreamvm_interp::ResidentProcessBifCall::into_owner_transfer);
        let port_call =
            port_call.map(dreamvm_interp::ResidentPortSettlementRequest::into_owner_transfer);
        let port_start = port_start.map(PendingSelectedPortStart::into_owner_transfer);
        PendingSelectedRootlessTraceFlight {
            lifecycle,
            cohorts,
            next,
            complete,
            relationship,
            relationship_call,
            relationship_result,
            relationship_settled,
            relationship_revoked,
            route_sources,
            retired,
            terminal_incident,
            port_birth,
            port_call,
            port_trace_phase,
            port_start,
            start_exit,
        }
    }
}

#[cfg(feature = "beam")]
impl PendingSelectedRootlessTraceFlight {
    pub(crate) fn restore(self) -> PendingSelectedRootlessTrace {
        let Self {
            lifecycle,
            cohorts,
            next,
            complete,
            relationship,
            relationship_call,
            relationship_result,
            relationship_settled,
            relationship_revoked,
            route_sources,
            retired,
            terminal_incident,
            port_birth,
            port_call,
            port_trace_phase,
            port_start,
            start_exit,
        } = self;
        let relationship_call =
            relationship_call.map(dreamvm_interp::ResidentProcessBifCallTransfer::restore);
        let port_call =
            port_call.map(dreamvm_interp::ResidentPortSettlementRequestTransfer::restore);
        let port_start = port_start.map(PendingSelectedPortStartFlight::restore);
        PendingSelectedRootlessTrace {
            lifecycle,
            cohorts,
            next,
            complete,
            relationship,
            relationship_call,
            relationship_result,
            relationship_settled,
            relationship_revoked,
            route_sources,
            retired,
            terminal_incident,
            port_birth,
            port_call,
            port_trace_phase,
            port_start,
            start_exit,
        }
    }
}

#[cfg(feature = "beam")]
pub(crate) struct PendingSelectedPortStartFlight {
    identity: Option<dreamvm_port::DetachedPreparedPortOpenIdentity>,
    handle: Option<tokio::runtime::Handle>,
    armed: Option<dreamvm_interp::ArmedResidentPortSettlementRequestTransfer>,
    caller: DreamPid,
    resume_ip: usize,
    out: Option<PreparedSelectedRelationshipTrace>,
    linked: Option<PreparedSelectedRelationshipTrace>,
    routes: Vec<dreamvm_trace::registry::SelectedPortTraceRoute>,
    error: Option<dreamvm_port::ResidentPortOpenError>,
    host_panicked: bool,
    incident: Option<crate::host_attachment::HostPanic>,
}

#[cfg(feature = "beam")]
impl PendingSelectedPortStart {
    pub(crate) fn into_owner_transfer(self) -> PendingSelectedPortStartFlight {
        let Self {
            identity,
            handle,
            armed,
            caller,
            resume_ip,
            out,
            linked,
            routes,
            error,
            host_panicked,
            incident,
        } = self;
        let armed =
            armed.map(dreamvm_interp::ArmedResidentPortSettlementRequest::into_owner_transfer);
        PendingSelectedPortStartFlight {
            identity,
            handle,
            armed,
            caller,
            resume_ip,
            out,
            linked,
            routes,
            error,
            host_panicked,
            incident,
        }
    }
}

#[cfg(feature = "beam")]
impl PendingSelectedPortStartFlight {
    fn restore(self) -> PendingSelectedPortStart {
        let Self {
            identity,
            handle,
            armed,
            caller,
            resume_ip,
            out,
            linked,
            routes,
            error,
            host_panicked,
            incident,
        } = self;
        let armed = armed.map(dreamvm_interp::ArmedResidentPortSettlementRequestTransfer::restore);
        PendingSelectedPortStart {
            identity,
            handle,
            armed,
            caller,
            resume_ip,
            out,
            linked,
            routes,
            error,
            host_panicked,
            incident,
        }
    }
}

#[cfg(feature = "beam")]
pub(crate) struct PendingSelectedRevokedSpawnFlight {
    trace: PendingSelectedRootlessTraceFlight,
    trace_arguments: Option<dreamvm_term::OwnedTerm>,
    reply_tag: Option<dreamvm_term::OwnedTerm>,
    monitor_tag: Option<dreamvm_term::OwnedTerm>,
    routes: Vec<dreamvm_trace::registry::SelectedProcTraceRoute>,
    target_routes: Vec<dreamvm_trace::registry::SelectedProcTraceRoute>,
    ordinary_routes: Vec<dreamvm_trace::registry::SelectedProcTraceRoute>,
    inheritance: Option<dreamvm_trace::registry::SelectedLinkTraceInheritance>,
    child_trace: Option<dreamvm_trace::registry::PreparedSelectedLinkTraceTarget>,
    unused_intent: Option<dreamvm_process::SpawnIntent>,
    containment: Option<PreparedRunningProcessBifContainmentFlight>,
}

#[cfg(feature = "beam")]
impl PendingSelectedRevokedSpawn {
    pub(crate) fn into_owner_transfer(
        self,
        forward: Option<crate::process_kernel::MaterializationContainmentForward>,
        inverse: &mut Option<crate::process_kernel::MaterializationContainmentInverse>,
    ) -> PendingSelectedRevokedSpawnFlight {
        let Self {
            trace,
            trace_arguments,
            reply_tag,
            monitor_tag,
            routes,
            target_routes,
            ordinary_routes,
            inheritance,
            child_trace,
            unused_intent,
            containment,
        } = self;
        let trace = trace.into_owner_transfer();
        let containment = transfer_single_containment(containment, forward, inverse);
        PendingSelectedRevokedSpawnFlight {
            trace,
            trace_arguments,
            reply_tag,
            monitor_tag,
            routes,
            target_routes,
            ordinary_routes,
            inheritance,
            child_trace,
            unused_intent,
            containment,
        }
    }
}

#[cfg(feature = "beam")]
impl PendingSelectedRevokedSpawnFlight {
    pub(crate) fn restore(
        self,
        inverse: Option<crate::process_kernel::MaterializationContainmentInverse>,
    ) -> PendingSelectedRevokedSpawn {
        let Self {
            trace,
            trace_arguments,
            reply_tag,
            monitor_tag,
            routes,
            target_routes,
            ordinary_routes,
            inheritance,
            child_trace,
            unused_intent,
            containment,
        } = self;
        let trace = trace.restore();
        let containment = restore_single_containment(containment, inverse);
        PendingSelectedRevokedSpawn {
            trace,
            trace_arguments,
            reply_tag,
            monitor_tag,
            routes,
            target_routes,
            ordinary_routes,
            inheritance,
            child_trace,
            unused_intent,
            containment,
        }
    }
}

// Transfer traversal preserves original cleanup and Closing authority.
#[cfg(feature = "beam")]
impl PreparedRunningProcessBifContainment {
    pub(crate) fn apply_pending_reservations(
        &mut self,
        visitor: &mut impl FnMut(&mut PreparedPendingResident),
    ) {
        visitor(&mut self.retry);
    }
}

#[cfg(feature = "beam")]
impl PreparedSelectedSendAdmission {
    pub(crate) fn apply_pending_reservations(
        &mut self,
        visitor: &mut impl FnMut(&mut PreparedPendingResident),
    ) {
        for containment in &mut self.containment {
            containment.apply_pending_reservations(visitor);
        }
    }
}

#[cfg(feature = "beam")]
impl PendingSelectedRevokedSpawnFlight {
    pub(crate) fn visit_pending_reservations(
        &self,
        visitor: &mut impl FnMut(PreparedPendingResident) -> Result<(), ResidentSeatError>,
    ) -> Result<(), ResidentSeatError> {
        if let Some(value) = &self.containment {
            value.visit_pending_reservations(visitor)?;
        }
        Ok(())
    }
}

#[cfg(feature = "beam")]
impl PendingSelectedRevokedSpawn {
    pub(crate) fn apply_pending_reservations(
        &mut self,
        visitor: &mut impl FnMut(&mut PreparedPendingResident),
    ) {
        if let Some(value) = &mut self.containment {
            value.apply_pending_reservations(visitor);
        }
    }
}

#[cfg(feature = "beam")]
pub(crate) enum PendingReservationProvenance<'a> {
    Active,
    Closing(
        &'a PreparedClosingResident,
        &'a dreamvm_process::PreparedSelectedOwnerExit,
    ),
}

#[cfg(feature = "beam")]
pub(crate) struct PreparedRunningProcessBifContainmentFlight {
    retry: PreparedPendingResident,
    terminal: PreparedTerminalOwnerFlight,
}

#[cfg(feature = "beam")]
pub(crate) struct PreparedRunningProcessBifContainmentForward {
    terminal: PreparedTerminalOwnerForward,
}

#[cfg(feature = "beam")]
pub(crate) struct PreparedRunningProcessBifContainmentInverse {
    terminal: PreparedTerminalOwnerInverse,
}

#[cfg(feature = "beam")]
impl PreparedRunningProcessBifContainment {
    fn prepare_owner_transfer_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<PreparedRunningProcessBifContainmentForward, TerminalTransferRefusal> {
        Ok(PreparedRunningProcessBifContainmentForward {
            terminal: self
                .terminal
                .cleanup
                .prepare_terminal_owner_transfer(scope, lease)?,
        })
    }

    fn into_prepared_owner_transfer(
        self,
        forward: PreparedRunningProcessBifContainmentForward,
    ) -> (
        PreparedRunningProcessBifContainmentFlight,
        PreparedRunningProcessBifContainmentInverse,
    ) {
        let (terminal, inverse) = self
            .terminal
            .cleanup
            .into_terminal_owner_transfer(forward.terminal);
        (
            PreparedRunningProcessBifContainmentFlight {
                retry: self.retry,
                terminal,
            },
            PreparedRunningProcessBifContainmentInverse { terminal: inverse },
        )
    }
}

#[cfg(feature = "beam")]
impl PreparedRunningProcessBifContainmentFlight {
    fn prepare_owner_restore_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<PreparedRunningProcessBifContainmentInverse, TerminalTransferRefusal> {
        Ok(PreparedRunningProcessBifContainmentInverse {
            terminal: self.terminal.prepare_terminal_owner_restore(scope, lease)?,
        })
    }

    fn validate_owner_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), TerminalTransferRefusal> {
        self.terminal.validate_terminal_owner_restore(scope, lease)
    }

    fn into_prepared_owner_restore(
        self,
        inverse: PreparedRunningProcessBifContainmentInverse,
    ) -> PreparedRunningProcessBifContainment {
        PreparedRunningProcessBifContainment {
            retry: self.retry,
            terminal: PreparedResidentTerminal {
                cleanup: self.terminal.into_terminal_owner_restore(inverse.terminal),
            },
        }
    }

    pub(crate) fn visit_pending_reservations(
        &self,
        visitor: &mut impl FnMut(PreparedPendingResident) -> Result<(), ResidentSeatError>,
    ) -> Result<(), ResidentSeatError> {
        visitor(self.retry)
    }
}

#[cfg(feature = "beam")]
pub(crate) struct PreparedSelectedSendAdmissionFlight {
    containment: Vec<PreparedRunningProcessBifContainmentFlight>,
    native_prepublication_complete: bool,
    native_source_retirement: Vec<dreamvm_process::ResidentSendSourceRetirement>,
    native_delivery_retirement: Vec<(
        dreamvm_process::PreparedResidentSignalDelivery,
        Vec<dreamvm_gc::ProcessSelectedSendCopyObservation>,
    )>,
}

#[cfg(feature = "beam")]
pub(crate) enum MaterializationContainmentForward {
    Single(PreparedRunningProcessBifContainmentForward),
    Admission {
        values: Vec<PreparedRunningProcessBifContainmentFlight>,
        forward: Vec<PreparedRunningProcessBifContainmentForward>,
        inverse: Vec<PreparedRunningProcessBifContainmentInverse>,
    },
}

#[cfg(feature = "beam")]
pub(crate) enum MaterializationContainmentInverse {
    Single(PreparedRunningProcessBifContainmentInverse),
    Admission {
        values: Vec<PreparedRunningProcessBifContainment>,
        inverse: Vec<PreparedRunningProcessBifContainmentInverse>,
    },
}

#[cfg(feature = "beam")]
pub(crate) fn prepare_single_containment_transfer(
    original: Option<&PreparedRunningProcessBifContainment>,
    scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    lease: &dreamvm_term::SchedulerTermLease,
) -> Result<Option<MaterializationContainmentForward>, TerminalTransferRefusal> {
    original
        .map(|owner| {
            owner
                .prepare_owner_transfer_storage(scope, lease)
                .map(MaterializationContainmentForward::Single)
        })
        .transpose()
}

#[cfg(feature = "beam")]
pub(crate) fn transfer_single_containment(
    original: Option<PreparedRunningProcessBifContainment>,
    forward: Option<MaterializationContainmentForward>,
    inverse: &mut Option<MaterializationContainmentInverse>,
) -> Option<PreparedRunningProcessBifContainmentFlight> {
    match (original, forward) {
        (None, None) => None,
        (Some(owner), Some(MaterializationContainmentForward::Single(forward))) => {
            let (flight, storage) = owner.into_prepared_owner_transfer(forward);
            *inverse = Some(MaterializationContainmentInverse::Single(storage));
            Some(flight)
        }
        _ => panic!("original containment forward shape"),
    }
}

#[cfg(feature = "beam")]
pub(crate) fn prepare_single_containment_restore(
    flight: Option<&PreparedRunningProcessBifContainmentFlight>,
    scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    lease: &dreamvm_term::SchedulerTermLease,
) -> Result<Option<MaterializationContainmentInverse>, TerminalTransferRefusal> {
    flight
        .map(|owner| {
            owner
                .prepare_owner_restore_storage(scope, lease)
                .map(MaterializationContainmentInverse::Single)
        })
        .transpose()
}

#[cfg(feature = "beam")]
pub(crate) fn validate_single_containment_restore(
    flight: Option<&PreparedRunningProcessBifContainmentFlight>,
    scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    lease: &dreamvm_term::SchedulerTermLease,
) -> Result<(), TerminalTransferRefusal> {
    if let Some(owner) = flight {
        owner.validate_owner_restore(scope, lease)?;
    }
    Ok(())
}

#[cfg(feature = "beam")]
pub(crate) fn restore_single_containment(
    flight: Option<PreparedRunningProcessBifContainmentFlight>,
    inverse: Option<MaterializationContainmentInverse>,
) -> Option<PreparedRunningProcessBifContainment> {
    match (flight, inverse) {
        (None, None) => None,
        (Some(owner), Some(MaterializationContainmentInverse::Single(inverse))) => {
            Some(owner.into_prepared_owner_restore(inverse))
        }
        _ => panic!("original containment inverse shape"),
    }
}

#[cfg(feature = "beam")]
impl PreparedSelectedSendAdmission {
    pub(crate) fn prepare_owner_transfer_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<MaterializationContainmentForward, TerminalTransferRefusal> {
        let mut values = Vec::new();
        values
            .try_reserve_exact(self.containment.capacity())
            .map_err(|_| TerminalTransferRefusal::Allocation)?;
        let mut forward = Vec::new();
        forward
            .try_reserve_exact(self.containment.len())
            .map_err(|_| TerminalTransferRefusal::Allocation)?;
        let mut inverse = Vec::new();
        inverse
            .try_reserve_exact(self.containment.len())
            .map_err(|_| TerminalTransferRefusal::Allocation)?;
        for value in &self.containment {
            forward.push(value.prepare_owner_transfer_storage(scope, lease)?);
        }
        Ok(MaterializationContainmentForward::Admission {
            values,
            forward,
            inverse,
        })
    }

    pub(crate) fn into_prepared_owner_transfer(
        self,
        storage: MaterializationContainmentForward,
        output: &mut Option<MaterializationContainmentInverse>,
    ) -> PreparedSelectedSendAdmissionFlight {
        let MaterializationContainmentForward::Admission {
            mut values,
            forward,
            mut inverse,
        } = storage
        else {
            panic!("original send admission forward shape")
        };
        let Self {
            mut containment,
            native_prepublication_complete,
            native_source_retirement,
            native_delivery_retirement,
        } = self;
        assert!(values.is_empty() && values.capacity() >= containment.len());
        assert_eq!(forward.len(), containment.len());
        assert!(inverse.is_empty() && inverse.capacity() >= containment.len());
        for (owner, forward) in containment.drain(..).zip(forward) {
            let (flight, original_inverse) = owner.into_prepared_owner_transfer(forward);
            values.push(flight);
            inverse.push(original_inverse);
        }
        *output = Some(MaterializationContainmentInverse::Admission {
            values: containment,
            inverse,
        });
        PreparedSelectedSendAdmissionFlight {
            containment: values,
            native_prepublication_complete,
            native_source_retirement,
            native_delivery_retirement,
        }
    }
}

#[cfg(feature = "beam")]
impl PreparedSelectedSendAdmissionFlight {
    pub(crate) fn prepare_owner_restore_storage(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<MaterializationContainmentInverse, TerminalTransferRefusal> {
        let mut values = Vec::new();
        values
            .try_reserve_exact(self.containment.capacity())
            .map_err(|_| TerminalTransferRefusal::Allocation)?;
        let mut inverse = Vec::new();
        inverse
            .try_reserve_exact(self.containment.len())
            .map_err(|_| TerminalTransferRefusal::Allocation)?;
        for value in &self.containment {
            inverse.push(value.prepare_owner_restore_storage(scope, lease)?);
        }
        Ok(MaterializationContainmentInverse::Admission { values, inverse })
    }

    pub(crate) fn validate_owner_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), TerminalTransferRefusal> {
        for value in &self.containment {
            value.validate_owner_restore(scope, lease)?;
        }
        Ok(())
    }

    pub(crate) fn into_prepared_owner_restore(
        self,
        storage: MaterializationContainmentInverse,
    ) -> PreparedSelectedSendAdmission {
        let MaterializationContainmentInverse::Admission {
            mut values,
            inverse,
        } = storage
        else {
            panic!("original send admission inverse shape")
        };
        assert!(values.is_empty() && values.capacity() >= self.containment.len());
        assert_eq!(inverse.len(), self.containment.len());
        for (flight, inverse) in self.containment.into_iter().zip(inverse) {
            values.push(flight.into_prepared_owner_restore(inverse));
        }
        PreparedSelectedSendAdmission {
            containment: values,
            native_prepublication_complete: self.native_prepublication_complete,
            native_source_retirement: self.native_source_retirement,
            native_delivery_retirement: self.native_delivery_retirement,
        }
    }

    pub(crate) fn visit_pending_reservations(
        &self,
        visitor: &mut impl FnMut(PreparedPendingResident) -> Result<(), ResidentSeatError>,
    ) -> Result<(), ResidentSeatError> {
        for value in &self.containment {
            value.visit_pending_reservations(visitor)?;
        }
        Ok(())
    }
}

#[cfg(feature = "beam")]
impl PendingSelectedRevokedSpawn {
    pub(crate) fn prepare_containment_forward(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        Option<crate::process_kernel::MaterializationContainmentForward>,
        TerminalTransferRefusal,
    > {
        prepare_single_containment_transfer(self.containment.as_ref(), scope, lease)
    }
}

#[cfg(feature = "beam")]
impl PendingSelectedRevokedSpawnFlight {
    pub(crate) fn prepare_containment_inverse(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        Option<crate::process_kernel::MaterializationContainmentInverse>,
        TerminalTransferRefusal,
    > {
        prepare_single_containment_restore(self.containment.as_ref(), scope, lease)
    }

    pub(crate) fn validate_containment_restore(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), TerminalTransferRefusal> {
        validate_single_containment_restore(self.containment.as_ref(), scope, lease)
    }
}

#[cfg(feature = "beam")]
impl PreparedRunningProcessBifContainmentFlight {
    pub(crate) fn visit_nested_terminal_reservations(
        &self,
        visitor: &mut impl FnMut(
            PreparedPendingResident,
            PendingReservationProvenance<'_>,
        ) -> Result<(), ResidentSeatError>,
    ) -> Result<(), ResidentSeatError> {
        self.terminal.visit_pending_reservations(visitor)
    }
}

#[cfg(feature = "beam")]
impl PreparedRunningProcessBifContainment {
    pub(crate) fn apply_nested_terminal_reservations(
        &mut self,
        visitor: &mut impl FnMut(&mut PreparedPendingResident),
    ) {
        apply_terminal_owner_pending_reservations(&mut self.terminal.cleanup, visitor);
    }
}

#[cfg(feature = "beam")]
impl PreparedSelectedSendAdmissionFlight {
    pub(crate) fn visit_nested_terminal_reservations(
        &self,
        visitor: &mut impl FnMut(
            PreparedPendingResident,
            PendingReservationProvenance<'_>,
        ) -> Result<(), ResidentSeatError>,
    ) -> Result<(), ResidentSeatError> {
        for owner in &self.containment {
            owner.visit_nested_terminal_reservations(visitor)?;
        }
        Ok(())
    }
}

#[cfg(feature = "beam")]
impl PreparedSelectedSendAdmission {
    pub(crate) fn apply_nested_terminal_reservations(
        &mut self,
        visitor: &mut impl FnMut(&mut PreparedPendingResident),
    ) {
        for owner in &mut self.containment {
            owner.apply_nested_terminal_reservations(visitor);
        }
    }
}

#[cfg(feature = "beam")]
impl PendingSelectedRevokedSpawnFlight {
    pub(crate) fn visit_nested_terminal_reservations(
        &self,
        visitor: &mut impl FnMut(
            PreparedPendingResident,
            PendingReservationProvenance<'_>,
        ) -> Result<(), ResidentSeatError>,
    ) -> Result<(), ResidentSeatError> {
        if let Some(owner) = &self.containment {
            owner.visit_nested_terminal_reservations(visitor)?;
        }
        Ok(())
    }
}

#[cfg(feature = "beam")]
impl PendingSelectedRevokedSpawn {
    pub(crate) fn apply_nested_terminal_reservations(
        &mut self,
        visitor: &mut impl FnMut(&mut PreparedPendingResident),
    ) {
        if let Some(owner) = &mut self.containment {
            owner.apply_nested_terminal_reservations(visitor);
        }
    }
}
