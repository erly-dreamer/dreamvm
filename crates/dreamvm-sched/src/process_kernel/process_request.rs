//! One resident-owned alias request, from FIFO admission through finite cleanup.

use super::*;
use dreamvm_messaging::{ProcessCallError, UnroutableDest};
use dreamvm_node_substrate::{ProcessRequest, ProcessRequestAck, ProcessRequestControl};
use dreamvm_process::{AliasMonitorMode, DistMonitorTarget, PendingDistDemonitor, PendingDistMonitor};

enum RequestTarget {
    Local { pid: DreamPid, name: Option<AtomIndex> },
    Remote(DistMonitorTarget),
}

enum RequestMonitor {
    Local,
    Routed {
        monitor: Option<dreamvm_process::PreparedResidentSignalDelivery>,
        demonitor: Option<dreamvm_process::PreparedResidentSignalDelivery>,
    },
    Remote {
        monitor: Option<dreamvm_process::PreparedSelectedDistMonitorAdmission>,
        demonitor: Option<dreamvm_process::PreparedSelectedDistDemonitorAdmission>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestPhase { Admission, Sending, Waiting, Cleanup }

/// Retained in the existing native execution home, never a PID side registry.
/// Every source is independently owned; live mailbox words stay in Process.
pub(crate) struct ResidentRequest {
    generation: u64,
    reference: DreamRef,
    destination: Option<SendDest>,
    source: Option<dreamvm_nif::EncodeRecipeTransfer>,
    deadline: Option<std::time::Instant>,
    control: Arc<ProcessRequestControl>,
    ack: Option<ProcessRequestAck>,
    target: Option<RequestTarget>,
    monitor: Option<RequestMonitor>,
    phase: RequestPhase,
    outcome: Option<Result<OwnedTerm, ProcessCallError>>,
    receive_trace: Option<crate::host_attachment::PendingSelectedNativeReceiveSettlement>,
}

impl ResidentRequest {
    fn new(request: ProcessRequest) -> Self {
        let ProcessRequest { generation, reference, destination, source, deadline, control, ack } = request;
        Self { generation, reference, destination: Some(destination), source: Some(source), deadline,
            control, ack: Some(ack), target: None, monitor: None, phase: RequestPhase::Admission,
            outcome: None, receive_trace: None }
    }

    fn expired(&self) -> bool {
        self.deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline)
    }

    /// Called after all resident loans have ended, including rejected admission.
    fn complete(mut self) {
        let outcome = self.outcome.take().unwrap_or(Err(ProcessCallError::Closed));
        retire_request_source(self.source.take());
        self.control.acknowledge_idle();
        if let Some(ack) = self.ack.take() { ack.complete(outcome); }
    }
}

impl Drop for ResidentRequest {
    fn drop(&mut self) {
        // Terminal home teardown has already revoked the resident's aliases
        // and monitors. Unpublished or detached sources retire after its loan.
        retire_request_source(self.source.take());
        retire_request_source(self.outcome.take());
        self.control.acknowledge_idle();
        if let Some(ack) = self.ack.take() { ack.complete(Err(ProcessCallError::Closed)); }
    }
}

fn retire_request_source(source: impl Sized) {
    if let Some(incident) = retire_selected_send_values(source) {
        crate::host_attachment::retire_panic_contained(incident);
    }
}

impl ProcessKernel {
    /// The route capability is the actual installed consumer, not node naming.
    fn request_remote_transport_available(&self) -> bool {
        #[cfg(feature = "beam")]
        { self.dist_outbox_publisher.is_some() }
        #[cfg(not(feature = "beam"))]
        { false }
    }

    fn resolve_request_target(&self, caller: &DreamPid, destination: &SendDest) -> Result<RequestTarget, ProcessCallError> {
        let local_pid = |pid: DreamPid, name| {
            if &pid == caller { Err(ProcessCallError::CallingSelf) }
            else { Ok(RequestTarget::Local { pid, name }) }
        };
        match destination {
            SendDest::LocalPid(pid) | SendDest::RemotePid(pid)
                if pid.local_parts(self.state.identity_domain()).is_some() => local_pid(pid.clone(), None),
            SendDest::LocalName(name) => {
                let name = AtomIndex::pack(name.clone(), 0, 0);
                match self.state.whereis_name(&name) {
                    Some(RegName::Pid(pid)) => local_pid(pid, Some(name)),
                    _ => Err(ProcessCallError::ServerDown(OwnedTerm::portable_atom(erly_symbols::Atom::known("noproc")))),
                }
            }
            SendDest::LocalPid(pid) | SendDest::RemotePid(pid) if self.request_remote_transport_available() =>
                Ok(RequestTarget::Remote(DistMonitorTarget::Pid(pid.clone()))),
            SendDest::RemoteName { node, name } if self.request_remote_transport_available() =>
                Ok(RequestTarget::Remote(DistMonitorTarget::Name {
                    name: AtomIndex::pack(name.clone(), 0, 0),
                    node: AtomIndex::pack(node.as_atom().clone(), 0, 0),
                })),
            _ => Err(ProcessCallError::Unroutable(UnroutableDest)),
        }
    }

    /// Reserve both monitor halves and the exact teardown before publication.
    fn prepare_request_monitor(&mut self, caller: &DreamPid, reference: &DreamRef, target: &RequestTarget) -> Result<RequestMonitor, ()> {
        let origin = self.with_resident_mut(caller, |process| {
            process.try_reserve_selected_process_monitor_origin()?;
            process.rare_mut().alias_monitors_out.try_reserve(1)
        });
        if !matches!(origin, Some(Ok(()))) { return Err(()); }
        match target {
            RequestTarget::Local { pid, name } if self.home_is_local(pid) => {
                match self.with_resident_mut(pid, |process| process.try_reserve_selected_process_monitor_target(name.is_some())) {
                    Some(Ok(())) => Ok(RequestMonitor::Local),
                    _ => Err(()),
                }
            }
            RequestTarget::Local { pid, name } => {
                let monitor = self.state.prepare_resident_delivery_route(pid)?.ok_or(())?
                    .prepare_process_monitor_with_name(reference.clone(), caller.clone(), name.clone())?;
                let demonitor = self.state.prepare_resident_delivery_route(pid)?.ok_or(())?
                    .prepare_process_demonitor(reference.clone())?;
                Ok(RequestMonitor::Routed { monitor: Some(monitor), demonitor: Some(demonitor) })
            }
            RequestTarget::Remote(target) => {
                let monitor = self.state.prepare_selected_dist_monitor(PendingDistMonitor {
                    watcher: caller.clone(), target: target.clone(), ref_: reference.clone(), connection_epoch: None,
                }).map_err(|_| ())?;
                let demonitor = self.state.prepare_selected_dist_demonitor(PendingDistDemonitor {
                    watcher: caller.clone(), target: target.clone(), ref_: reference.clone(), connection_epoch: None,
                }).map_err(|_| ())?;
                Ok(RequestMonitor::Remote { monitor: Some(monitor), demonitor: Some(demonitor) })
            }
        }
    }

    fn commit_request_monitor(&mut self, caller: &DreamPid, reference: &DreamRef, target: &RequestTarget, monitor: &mut RequestMonitor) -> bool {
        match (target, monitor) {
            (RequestTarget::Local { pid, name }, RequestMonitor::Local) => self.with_resident_owner(|owner| {
                ResidentCallbackContext::monitor(owner, caller, pid, reference.clone(), name.clone()).is_some()
            }),
            (RequestTarget::Local { pid, name }, RequestMonitor::Routed { monitor, .. }) => {
                let local_node = AtomIndex::pack(self.state.local_node(), 0, 0);
                self.with_resident_mut(caller, |process| {
                    match name {
                        Some(name) => process.commit_selected_local_name_monitor_origin(reference.clone(), name.clone(), local_node, pid.clone()),
                        None => process.commit_selected_process_monitor_origin(reference.clone(), pid.clone()),
                    }
                });
                self.with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(owner, monitor.take().expect("one admitted monitor"))
                }).unwrap_or_else(|incident| { crate::host_attachment::retire_panic_contained(incident); false })
            }
            (RequestTarget::Remote(target), RequestMonitor::Remote { monitor, .. }) => {
                self.with_resident_mut(caller, |process| match target {
                    DistMonitorTarget::Pid(pid) => process.commit_selected_process_monitor_origin(reference.clone(), pid.clone()),
                    DistMonitorTarget::Name { name, node } => process.commit_selected_process_name_monitor_origin(reference.clone(), name.clone(), node.clone()),
                });
                self.state.commit_selected_dist_monitor(monitor.take().expect("one admitted remote monitor"));
                true
            }
            _ => unreachable!("one request retains its exact monitor target"),
        }
    }

    /// Alias shutdown linearizes before the fixed receive prefix is captured.
    /// The original Name target remains in the reserved remote demonitor.
    fn retire_request_monitor(&mut self, caller: &DreamPid, request: &mut ResidentRequest) {
        self.state.remove_alias(&request.reference);
        if let Some(monitor) = request.monitor.as_mut() {
            match monitor {
                RequestMonitor::Local => {
                    if let Some(RequestTarget::Local { pid, .. }) = request.target.as_ref() {
                        self.with_resident_owner(|owner| {
                            ResidentCallbackContext::commit_selected_process_demonitor(owner, caller, Some(pid), &request.reference)
                        });
                    }
                }
                RequestMonitor::Routed { monitor, demonitor } => {
                    if monitor.is_none()
                        && let Some(delivery) = demonitor.take()
                    {
                        if let Err(incident) = self.with_resident_owner(|owner| dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)) {
                            crate::host_attachment::retire_panic_contained(incident);
                        }
                    }
                }
                RequestMonitor::Remote { monitor, demonitor } => {
                    if monitor.is_none()
                        && let Some(demonitor) = demonitor.take()
                    { self.state.commit_selected_dist_demonitor(demonitor); }
                }
            }
        }
        self.with_resident_mut(caller, |process| {
            process.take_selected_process_monitor_origin(&request.reference);
            process.flush_selected_materialized_monitor_messages(&request.reference);
            process.begin_native_request_cleanup();
        });
        request.monitor = None;
        request.phase = RequestPhase::Cleanup;
    }
}
