//! One resident-owned alias request, from FIFO admission through finite cleanup.

use super::*;
use dreamvm_messaging::{ProcessCallError, UnroutableDest};
use dreamvm_node_substrate::{
    ProcessRequest, ProcessRequestAck, ProcessRequestControl, ProcessRequestStorage,
};
use dreamvm_process::{
    AliasMonitorMode, DistMonitorTarget, PendingDistDemonitor, PendingDistMonitor,
};

// Bound protocol/duplicate cleanup work in one owner drive. This is physical
// service work, independent of a process's BEAM reduction allowance.
pub(crate) const REQUEST_SERVICE_WORK: usize = 64;

#[cfg(feature = "beam")]
fn request_wake_deadline_ms(clock_ns: i64, remaining: std::time::Duration) -> u64 {
    let deadline_ns = u128::try_from(clock_ns.max(0))
        .expect("a nonnegative clock fits u128")
        .saturating_add(remaining.as_nanos());
    u64::try_from(deadline_ns.div_ceil(1_000_000)).unwrap_or(u64::MAX)
}

enum RequestTarget {
    Local {
        pid: DreamPid,
        name: Option<AtomIndex>,
    },
    Remote(DistMonitorTarget),
}

enum RequestMonitor {
    Local,
    Routed(Box<[RoutedRequestMonitor; 1]>),
    Remote {
        monitor: Option<dreamvm_process::PreparedSelectedDistMonitorAdmission>,
        demonitor: Option<dreamvm_process::PreparedSelectedDistDemonitorAdmission>,
    },
}

struct RoutedRequestMonitor {
    monitor: Option<dreamvm_process::PreparedResidentSignalDelivery>,
    demonitor: Option<dreamvm_process::PreparedResidentSignalDelivery>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestPhase {
    Admission,
    Sending,
    Publishing,
    Waiting,
    Cleanup,
}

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
    matched: Option<(OwnedTerm, dreamvm_process::ResidentFiberReceiveMatchKind)>,
}

pub(crate) type ResidentRequestBox = Box<[ResidentRequest; 1]>;

enum RequestStep {
    Waiting,
    Advanced,
    Retry,
    Complete,
}

pub(crate) enum FiberRequestDrive {
    Ready {
        resume: dreamvm_fiber::channel::Resume,
        #[cfg(not(feature = "beam"))]
        work_performed: usize,
    },
    Waiting {
        #[cfg(not(feature = "beam"))]
        work_performed: usize,
    },
    Retry {
        #[cfg(not(feature = "beam"))]
        work_performed: usize,
    },
}

enum FiberRequestSource {
    Recipe(dreamvm_nif::EncodeRecipeTransfer),
    Build {
        owned: Vec<OwnedTerm>,
        plan: dreamvm_term::PreparedTermBuildPlanTransfer,
    },
    Owned(OwnedTerm),
}

/// One Fiber operation, including fan-out, retained by its existing Task or
/// native-only coroutine home. One grouped scan owns the Process detach slot;
/// per-destination members retain the same request transaction used by hosts.
pub(crate) struct FiberRequestGroup {
    destinations: Vec<Option<SendDest>>,
    references: Vec<DreamRef>,
    controls: Vec<Arc<ProcessRequestControl>>,
    members: Vec<Option<ResidentRequest>>,
    responses: Vec<Option<tokio::sync::oneshot::Receiver<Result<OwnedTerm, ProcessCallError>>>>,
    outcomes: Vec<(DreamPid, Result<OwnedTerm, ProcessCallError>)>,
    finished: Vec<bool>,
    submissions: Vec<ProcessRequestStorage>,
    source: Option<FiberRequestSource>,
    scan_refs: Vec<DreamRef>,
    scan_members: Vec<usize>,
    focus: Option<usize>,
    deadline: Option<std::time::Instant>,
    next_envelope: usize,
    submitted: bool,
    multiple: bool,
}

impl FiberRequestGroup {
    #[cfg(not(feature = "beam"))]
    pub(crate) fn deadline(&self) -> Option<std::time::Instant> {
        self.deadline
    }
    #[cfg(feature = "beam")]
    pub(crate) fn may_publish_send(&self, reference: &DreamRef) -> bool {
        self.members
            .iter()
            .flatten()
            .find(|member| &member.reference == reference)
            .expect("one source-bound request")
            .may_publish_send()
    }
    #[cfg(feature = "beam")]
    pub(crate) fn begin_send_publication(&mut self, reference: &DreamRef) -> bool {
        self.members
            .iter_mut()
            .flatten()
            .find(|member| &member.reference == reference)
            .expect("the exact send retains its original request")
            .begin_send_publication()
    }
    #[cfg(feature = "beam")]
    pub(crate) fn sent(&mut self, reference: &DreamRef) {
        let member = self
            .members
            .iter_mut()
            .flatten()
            .find(|member| &member.reference == reference)
            .expect("the exact published request retains its send terminal");
        assert!(matches!(
            member.phase,
            RequestPhase::Sending | RequestPhase::Publishing
        ));
        member.phase = RequestPhase::Waiting;
    }

    fn needs_service(&self) -> bool {
        !self.submitted
            || self
                .members
                .iter()
                .flatten()
                .any(ResidentRequest::needs_service)
            || self
                .responses
                .iter()
                .enumerate()
                .any(|(index, response)| response.is_some() && self.members[index].is_none())
    }
    fn admission_index(&self, request: &ProcessRequest) -> Option<usize> {
        self.references
            .iter()
            .position(|reference| reference == &request.reference)
            .filter(|&index| {
                !self.finished[index]
                    && self.members[index].is_none()
                    && Arc::ptr_eq(&self.controls[index], &request.control)
            })
    }

    fn into_resume(mut self) -> dreamvm_fiber::channel::Resume {
        let outcomes = std::mem::take(&mut self.outcomes);
        if self.multiple {
            dreamvm_fiber::channel::Resume::ProcessRequests(outcomes)
        } else {
            dreamvm_fiber::channel::Resume::ProcessRequest(
                outcomes
                    .into_iter()
                    .next()
                    .expect("one single request outcome")
                    .1,
            )
        }
    }
}

impl Drop for FiberRequestGroup {
    fn drop(&mut self) {
        // A live Fiber owns its request until cleanup. Terminal coroutine
        // teardown uses the Process's original alias/monitor close instead.
        for control in &self.controls {
            control.cancel();
        }
        retire_request_source(self.source.take());
        retire_request_source(std::mem::take(&mut self.submissions));
        retire_request_source(std::mem::take(&mut self.members));
        retire_request_source(std::mem::take(&mut self.responses));
        retire_request_source(std::mem::take(&mut self.outcomes));
    }
}

impl ResidentRequest {
    #[cfg(feature = "beam")]
    fn may_publish_send(&self) -> bool {
        self.phase == RequestPhase::Publishing || (!self.control.is_cancelled() && !self.expired())
    }
    pub(crate) fn begin_send_publication(&mut self) -> bool {
        if self.phase == RequestPhase::Publishing {
            return true;
        }
        assert!(self.phase == RequestPhase::Sending);
        if self.control.is_cancelled() || self.expired() {
            return false;
        }
        self.phase = RequestPhase::Publishing;
        true
    }
    pub(crate) fn blocks_later_effect(&self) -> bool {
        !matches!(self.phase, RequestPhase::Sending | RequestPhase::Publishing)
    }
    pub(crate) fn needs_service(&self) -> bool {
        self.phase != RequestPhase::Waiting
            || self.receive_trace.is_some()
            || self.matched.is_some()
            || self.control.is_cancelled()
            || self.expired()
    }
    fn new(request: ProcessRequest) -> Self {
        let ProcessRequest {
            generation,
            reference,
            destination,
            source,
            deadline,
            control,
            ack,
        } = request;
        Self {
            generation,
            reference,
            destination: Some(destination),
            source: Some(source),
            deadline,
            control,
            ack: Some(ack),
            target: None,
            monitor: None,
            phase: RequestPhase::Admission,
            outcome: None,
            receive_trace: None,
            matched: None,
        }
    }

    fn expired(&self) -> bool {
        self.deadline
            .is_some_and(|deadline| std::time::Instant::now() >= deadline)
    }

    /// Called after all resident loans have ended, including rejected admission.
    fn complete(mut self) {
        let outcome = self.outcome.take().unwrap_or(Err(ProcessCallError::Closed));
        retire_request_source(self.source.take());
        self.control.acknowledge_idle();
        if let Some(ack) = self.ack.take() {
            ack.complete(outcome);
        }
    }
}

impl Drop for ResidentRequest {
    fn drop(&mut self) {
        // Terminal home teardown has already revoked the resident's aliases
        // and monitors. Unpublished or detached sources retire after its loan.
        retire_request_source(self.source.take());
        retire_request_source(self.outcome.take());
        retire_request_source(self.matched.take());
        self.control.acknowledge_idle();
        if let Some(ack) = self.ack.take() {
            ack.complete(Err(ProcessCallError::Closed));
        }
    }
}

fn retire_request_source(source: impl Sized) {
    if let Some(incident) = retire_selected_send_values(source) {
        crate::host_attachment::retire_panic_contained(incident);
    }
}

fn request_message_outcome(
    message: OwnedTerm,
    kind: dreamvm_process::ResidentFiberReceiveMatchKind,
) -> Result<Result<OwnedTerm, ProcessCallError>, OwnedTerm> {
    use dreamvm_process::ResidentFiberReceiveMatchKind as Kind;
    let index = match kind {
        Kind::Reply => 1,
        Kind::Down => 4,
        Kind::Other => unreachable!("strict request receive excludes malformed envelopes"),
    };
    let path = match dreamvm_term::OwnedTermRolePath::root().tuple_field(index) {
        Ok(path) => path,
        Err(_) => return Err(message),
    };
    let mut paths = Vec::new();
    if paths.try_reserve_exact(1).is_err() {
        return Err(message);
    }
    paths.push(path);
    let selected = match message.select_same_backing_roles(paths.into_boxed_slice()) {
        Ok(selected) => selected,
        Err(failure)
            if failure.rejection == dreamvm_term::OwnedTermRoleSelectionRejection::Storage =>
        {
            return Err(failure.source);
        }
        Err(failure) => panic!(
            "a strict request match retains its canonical result role: {:?}",
            failure.rejection
        ),
    };
    let value = selected
        .into_roles()
        .pop()
        .expect("one canonical request result role");
    Ok(match kind {
        Kind::Reply => Ok(value),
        Kind::Down => Err(ProcessCallError::ServerDown(value)),
        Kind::Other => unreachable!(),
    })
}

impl ProcessKernel {
    fn take_fiber_requests(&mut self, caller: &DreamPid) -> Option<Box<[FiberRequestGroup; 1]>> {
        #[cfg(feature = "beam")]
        {
            self.with_beam_task_mut(caller, |task| task.pending_process_requests.take())
                .flatten()
        }
        #[cfg(not(feature = "beam"))]
        {
            self.fibers
                .get_mut(caller)
                .and_then(|fiber| fiber.requests.take())
        }
    }

    fn restore_fiber_requests(&mut self, caller: &DreamPid, group: Box<[FiberRequestGroup; 1]>) {
        #[cfg(feature = "beam")]
        {
            let mut group = Some(group);
            self.with_beam_task_mut(caller, |task| {
                assert!(
                    task.pending_process_requests
                        .replace(group.take().expect("one original group"))
                        .is_none()
                );
            });
            retire_request_source(group);
        }
        #[cfg(not(feature = "beam"))]
        {
            let mut group = Some(group);
            if let Some(fiber) = self.fibers.get_mut(caller) {
                assert!(
                    fiber
                        .requests
                        .replace(group.take().expect("one original group"))
                        .is_none()
                );
            }
            retire_request_source(group);
        }
    }

    fn nominate_fiber_request_work(&mut self, caller: &DreamPid) {
        #[cfg(feature = "beam")]
        {
            let prepared = match self
                .residents
                .prepare_pending_pid(caller, PendingResidentKind::Trap)
            {
                Ok(prepared) => prepared,
                Err(ResidentSeatError::StaleDirectory | ResidentSeatError::ForeignPid) => return,
                Err(error) => {
                    panic!("an admitted Fiber retains its pending trap capacity: {error:?}")
                }
            };
            self.with_rescheduled_resident_mut(caller, |process| {
                process.status = ProcessStatus::Runnable;
                process.trap_wants_mailbox = true;
            });
            self.residents.commit_prepared_pending(prepared);
        }
        #[cfg(not(feature = "beam"))]
        let _ = caller;
    }

    fn fiber_request_admission_index(
        &mut self,
        caller: &DreamPid,
        request: &ProcessRequest,
    ) -> Option<usize> {
        let group = self.take_fiber_requests(caller)?;
        let index = group[0].admission_index(request);
        self.restore_fiber_requests(caller, group);
        index
    }

    /// Reserve every result/source seat before publishing any sibling. The
    /// shared deadline already includes source preparation and FIFO retries.
    pub(crate) fn start_fiber_requests(
        &mut self,
        caller: &DreamPid,
        destinations: Vec<dreamvm_messaging::Dest>,
        recipe: dreamvm_nif::EncodeRecipe,
        deadline: Option<std::time::Instant>,
        multiple: bool,
    ) -> Result<(), dreamvm_fiber::channel::Resume> {
        let unavailable = || {
            if multiple {
                dreamvm_fiber::channel::Resume::ProcessRequestsUnavailable
            } else {
                dreamvm_fiber::channel::Resume::ProcessRequest(Err(
                    ProcessCallError::EncodingUnavailable,
                ))
            }
        };
        let count = destinations.len();
        let mut group = FiberRequestGroup {
            destinations: Vec::new(),
            references: Vec::new(),
            controls: Vec::new(),
            members: Vec::new(),
            responses: Vec::new(),
            outcomes: Vec::new(),
            finished: Vec::new(),
            submissions: Vec::new(),
            source: None,
            scan_refs: Vec::new(),
            scan_members: Vec::new(),
            focus: None,
            deadline,
            next_envelope: 0,
            submitted: false,
            multiple,
        };
        if group.destinations.try_reserve_exact(count).is_err()
            || group.references.try_reserve_exact(count).is_err()
            || group.controls.try_reserve_exact(count).is_err()
            || group.members.try_reserve_exact(count).is_err()
            || group.responses.try_reserve_exact(count).is_err()
            || group.outcomes.try_reserve_exact(count).is_err()
            || group.finished.try_reserve_exact(count).is_err()
            || group.submissions.try_reserve_exact(count).is_err()
            || group.scan_refs.try_reserve_exact(count).is_err()
            || group.scan_members.try_reserve_exact(count).is_err()
        {
            retire_request_source(recipe);
            return Err(unavailable());
        }
        for (index, destination) in destinations.into_iter().enumerate() {
            use dreamvm_messaging::Dest;
            let label = match &destination {
                Dest::Pid(pid) => pid.clone(),
                _ => caller.clone(),
            };
            let destination = match destination {
                Dest::Pid(pid) => Ok(if pid.local_parts(self.state.identity_domain()).is_some() {
                    SendDest::LocalPid(pid)
                } else {
                    SendDest::RemotePid(pid)
                }),
                Dest::Name(name) => Ok(SendDest::LocalName(name)),
                Dest::NameOnNode(name, node) if self.state.is_local_node(node.as_atom()) => {
                    Ok(SendDest::LocalName(name))
                }
                Dest::NameOnNode(name, node) => Ok(SendDest::RemoteName { name, node }),
                Dest::Alias(_) | Dest::Global(_) | Dest::Via(_, _) => {
                    Err(ProcessCallError::Unavailable)
                }
            };
            let (destination, outcome, finished) = match destination {
                Ok(destination) => (Some(destination), Err(ProcessCallError::Closed), false),
                Err(error) => (None, Err(error), true),
            };
            group.destinations.push(destination);
            group.outcomes.push((label, outcome));
            group.finished.push(finished);
            group.references.push(
                self.state
                    .identity_domain()
                    .mint_process_alias(caller)
                    .expect("the request owner belongs to its VM"),
            );
            group
                .controls
                .push(ProcessRequestControl::new(index as u64 + 1));
            group.members.push(None);
            group.responses.push(None);
        }
        group.source = Some(FiberRequestSource::Recipe(recipe.into_transfer()));
        #[cfg(feature = "beam")]
        {
            let mut retained = Some(group);
            let installed = self
                .with_beam_task_mut(caller, |task| {
                    match task.try_install_fiber_request_group(
                        retained.take().expect("one admitted group"),
                    ) {
                        Ok(()) => true,
                        Err(group) => {
                            retained = Some(group);
                            false
                        }
                    }
                })
                .unwrap_or(false);
            if !installed {
                retire_request_source(retained);
                return Err(unavailable());
            }
            if let Some(deadline) = deadline {
                self.arm_fiber_request_wake(caller, deadline);
            }
        }
        #[cfg(not(feature = "beam"))]
        {
            let mut storage = Vec::new();
            if storage.try_reserve_exact(1).is_err() || storage.capacity() != 1 {
                retire_request_source(group);
                return Err(unavailable());
            }
            storage.push(group);
            let storage: Box<[FiberRequestGroup; 1]> = storage
                .into_boxed_slice()
                .try_into()
                .ok()
                .expect("one request group");
            let Some(fiber) = self.fibers.get_mut(caller) else {
                return Err(unavailable());
            };
            assert!(fiber.requests.replace(storage).is_none());
        }
        Ok(())
    }

    /// Advance one grouped scan. The same member step handles matched source,
    /// seq_trace, monitor retirement and the finite final prefix for all homes.
    pub(crate) fn drive_fiber_requests(&mut self, caller: &DreamPid) -> FiberRequestDrive {
        let Some(mut storage) = self.take_fiber_requests(caller) else {
            return FiberRequestDrive::Waiting {
                #[cfg(not(feature = "beam"))]
                work_performed: 0,
            };
        };
        let group = &mut storage[0];
        let mut retry = false;
        let mut work_performed = 0usize;
        for _ in 0..REQUEST_SERVICE_WORK {
            if work_performed >= REQUEST_SERVICE_WORK {
                retry = true;
                break;
            }
            for index in 0..group.responses.len() {
                let Some(response) = &mut group.responses[index] else {
                    continue;
                };
                match response.try_recv() {
                    Ok(outcome) => {
                        group.outcomes[index].1 = outcome;
                        group.finished[index] = true;
                        group.responses[index] = None;
                    }
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
                    Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                        group.outcomes[index].1 = Err(ProcessCallError::Closed);
                        group.finished[index] = true;
                        group.responses[index] = None;
                    }
                }
            }
            if group.finished.iter().all(|finished| *finished) {
                #[cfg(feature = "beam")]
                self.clear_fiber_wake(caller);
                let [group] = *storage;
                return FiberRequestDrive::Ready {
                    resume: group.into_resume(),
                    #[cfg(not(feature = "beam"))]
                    work_performed,
                };
            }
            if !group.submitted {
                if !self.prepare_fiber_request_submissions(caller, group) {
                    retry = true;
                    break;
                }
                if !group.submitted {
                    continue;
                }
                // The existing trusted FIFO preserves all earlier accepted
                // effects; each command still owns its full transaction.
                for request in group.submissions.drain(..) {
                    if let Err(error) = self.host_op_tx.send(HostOp::RequestInProcess {
                        pid: caller.clone(),
                        request,
                    }) {
                        let HostOp::RequestInProcess { request, .. } = error.0 else {
                            unreachable!()
                        };
                        request.reject(ProcessCallError::Closed);
                    }
                }
                break;
            }
            if group.focus.is_none() {
                group.focus = group.members.iter().position(|member| {
                    member.as_ref().is_some_and(|member| {
                        member.phase == RequestPhase::Cleanup
                            || member.receive_trace.is_some()
                            || member.matched.is_some()
                            || (matches!(
                                member.phase,
                                RequestPhase::Waiting | RequestPhase::Sending
                            ) && (member.control.is_cancelled() || member.expired()))
                    })
                });
            }
            if let Some(index) = group.focus {
                let member = group.members[index]
                    .as_mut()
                    .expect("focused admitted request");
                match self.step_process_request(caller, member, false, &mut work_performed) {
                    RequestStep::Complete => {
                        group.members[index]
                            .take()
                            .expect("one completed member")
                            .complete();
                        group.focus = None;
                    }
                    RequestStep::Advanced => {}
                    RequestStep::Waiting => break,
                    RequestStep::Retry => {
                        retry = true;
                        break;
                    }
                }
                continue;
            }
            // Keep the watched-ref set stable while the single Process
            // detach operation is in flight. Finish sibling admission/send
            // before beginning the first grouped receive.
            if group.responses.iter().enumerate().any(|(index, response)| {
                response.is_some()
                    && group.members[index].as_ref().is_none_or(|member| {
                        matches!(
                            member.phase,
                            RequestPhase::Sending | RequestPhase::Publishing
                        )
                    })
            }) {
                break;
            }
            group.scan_refs.clear();
            group.scan_members.clear();
            for (index, member) in group.members.iter().enumerate() {
                if let Some(member) = member
                    && member.phase == RequestPhase::Waiting
                {
                    group.scan_refs.push(member.reference.clone());
                    group.scan_members.push(index);
                }
            }
            if group.scan_refs.is_empty() {
                break;
            }
            let budget = REQUEST_SERVICE_WORK.saturating_sub(work_performed);
            let taken = self.take_process_request_messages(caller, &group.scan_refs, false, budget);
            work_performed = work_performed.saturating_add(taken.work_performed);
            match taken.result {
                Ok(Some((message, watched, kind, token))) => {
                    let index = group.scan_members[watched];
                    let member = group.members[index]
                        .as_mut()
                        .expect("one grouped watched member");
                    if let Some(token) = token {
                        member.receive_trace = Some(
                            crate::host_attachment::PendingSelectedNativeReceiveSettlement::Native(
                                dreamvm_rust_process::SelectedNativeReceiveTrace::new(
                                    message.clone(),
                                    token,
                                ),
                            ),
                        );
                    }
                    member.matched = Some((message, kind));
                    group.focus = Some(index);
                }
                Ok(None) => break,
                Err(dreamvm_process::ResidentNativeMailboxTakeFailure::Term(error)) => {
                    panic!("an admitted request retains its valid mailbox term: {error:?}")
                }
                Err(dreamvm_process::ResidentNativeMailboxTakeFailure::Projection(error)) => {
                    panic!("an admitted request retains its valid mailbox projection: {error:?}")
                }
                Err(_) => {
                    retry = true;
                    break;
                }
            }
        }
        retry |= group.needs_service();
        #[cfg(feature = "beam")]
        let deadline = group.deadline;
        self.restore_fiber_requests(caller, storage);
        #[cfg(feature = "beam")]
        if !retry
            && let Some(deadline) = deadline
            && self.with_resident(caller, |process| process.fiber_wake_timer().is_none())
                == Some(true)
        {
            // An early or clock-compressed wake is only a prompt. The retained
            // Instant remains authority until it expires or the request ends.
            self.arm_fiber_request_wake(caller, deadline);
        }
        if retry {
            FiberRequestDrive::Retry {
                #[cfg(not(feature = "beam"))]
                work_performed,
            }
        } else {
            FiberRequestDrive::Waiting {
                #[cfg(not(feature = "beam"))]
                work_performed,
            }
        }
    }

    #[cfg(feature = "beam")]
    fn arm_fiber_request_wake(&mut self, caller: &DreamPid, deadline: std::time::Instant) {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        // Sample the full selected clock after the remaining duration. Rounding
        // the absolute nanosecond sum avoids either operand losing a fraction.
        let wake = request_wake_deadline_ms(dreamvm_timer::now_ns(), remaining);
        self.arm_fiber_wake(caller, wake);
    }

    fn prepare_fiber_request_submissions(
        &mut self,
        caller: &DreamPid,
        group: &mut FiberRequestGroup,
    ) -> bool {
        if group
            .deadline
            .is_some_and(|deadline| std::time::Instant::now() >= deadline)
        {
            for (index, (_, outcome)) in group.outcomes.iter_mut().enumerate() {
                if !group.finished[index] {
                    *outcome = Err(ProcessCallError::Timeout);
                    group.finished[index] = true;
                }
            }
            retire_request_source(group.source.take());
            retire_request_source(std::mem::take(&mut group.responses));
            retire_request_source(std::mem::take(&mut group.submissions));
            return true;
        }
        let source = group.source.take().expect("prepublication source retained");
        let request = match source {
            FiberRequestSource::Recipe(recipe) => {
                let (owned, plan) = recipe.restore().into_parts();
                group.source = Some(FiberRequestSource::Build {
                    owned,
                    plan: plan.into_transfer(),
                });
                return true;
            }
            FiberRequestSource::Build { owned, plan } => {
                match dreamvm_gc::ProcessHeap::build_off_vm_owned_plan_recoverable(
                    self.state.term_domain_lease(),
                    owned,
                    plan.restore(),
                    |atom: erly_symbols::Atom| self.atom_table.intern(atom.as_str()),
                ) {
                    Ok((request, false)) => request,
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Retry {
                        owned,
                        plan,
                    }) => {
                        group.source = Some(FiberRequestSource::Build {
                            owned,
                            plan: plan.into_transfer(),
                        });
                        return false;
                    }
                    Ok((request, true)) => {
                        retire_request_source(request);
                        self.fail_fiber_request_preparation(group, None);
                        return true;
                    }
                    Err(dreamvm_gc::OffVmRecoverableOwnedTermBuildFailure::Fatal { .. }) => {
                        self.fail_fiber_request_preparation(group, None);
                        return true;
                    }
                }
            }
            FiberRequestSource::Owned(request) => request,
        };
        while group.next_envelope < group.destinations.len() {
            let index = group.next_envelope;
            if group.finished[index] {
                group.next_envelope += 1;
                continue;
            }
            let envelope = dreamvm_messaging::ProcessRequestEnvelope::new(
                caller,
                &group.references[index],
                &request,
            );
            let envelope = match dreamvm_nif::EncodeRecipe::try_from_borrowed_in(
                &envelope,
                self.state.identity_domain(),
            ) {
                Ok(envelope) => envelope,
                Err(failure) => {
                    let (roles, rejection, incident) = failure.into_parts();
                    retire_request_source(roles);
                    if let Some(incident) = incident {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                    group.source = Some(FiberRequestSource::Owned(request));
                    if matches!(rejection, Some(dreamvm_nif::EncodeRejection::Storage)) {
                        return false;
                    }
                    self.fail_fiber_request_preparation(group, rejection);
                    return true;
                }
            };
            let Some(mut request_storage) = ProcessRequestStorage::try_new() else {
                retire_request_source(envelope.into_transfer());
                group.outcomes[index].1 = Err(ProcessCallError::EncodingUnavailable);
                group.finished[index] = true;
                group.next_envelope += 1;
                continue;
            };
            let (ack, response) = ProcessRequestAck::channel();
            group.responses[index] = Some(response);
            let request = ProcessRequest {
                generation: group.controls[index].generation(),
                reference: group.references[index].clone(),
                destination: group.destinations[index]
                    .take()
                    .expect("one source-bound destination"),
                source: envelope.into_transfer(),
                deadline: group.deadline,
                control: Arc::clone(&group.controls[index]),
                ack,
            };
            request_storage.install(request);
            group.submissions.push(request_storage);
            group.next_envelope += 1;
        }
        retire_request_source(request);
        group.submitted = true;
        true
    }

    fn fail_fiber_request_preparation(
        &mut self,
        group: &mut FiberRequestGroup,
        rejection: Option<dreamvm_nif::EncodeRejection>,
    ) {
        retire_request_source(group.source.take());
        retire_request_source(std::mem::take(&mut group.responses));
        retire_request_source(std::mem::take(&mut group.submissions));
        for (index, (_, outcome)) in group.outcomes.iter_mut().enumerate() {
            if !group.finished[index] {
                *outcome = Err(match &rejection {
                    Some(rejection) => ProcessCallError::EncodeRejected(rejection.clone()),
                    None => ProcessCallError::EncodingUnavailable,
                });
                group.finished[index] = true;
            }
        }
    }
    /// Stateful context effects keep the existing FIFO while abandoned owner
    /// work retires. Service prompts and terminal completion keep their own
    /// priorities and must remain able to make that progress.
    pub(crate) fn defer_resident_effect_until_idle(
        &mut self,
        subject: DreamPid,
        generation: DirectoryGeneration,
        op: dreamvm_node_substrate::ResidentHostOp,
    ) -> Option<dreamvm_node_substrate::ResidentHostOp> {
        use dreamvm_node_substrate::ResidentHostOp as Op;
        if self
            .state
            .pid_directory_handle()
            .directory_generation(&subject)
            != Some(generation)
        {
            return Some(op);
        }
        let fenced = match &op {
            Op::SendSource { .. }
            | Op::ReplySource { .. }
            | Op::ExitSource { .. }
            | Op::ArmNativeTimerSource { .. }
            | Op::ArmSubstrateTimer { .. }
            | Op::CancelNativeTimer { .. }
            | Op::CancelSubstrateTimer { .. }
            | Op::ReadNativeTimer { .. }
            | Op::Monitor { .. }
            | Op::Demonitor { .. }
            | Op::Link { .. }
            | Op::Unlink { .. }
            | Op::MonitorNodes { .. }
            | Op::TrapSignal { .. }
            | Op::ApplyInProcess { .. }
            | Op::ApplyMfa { .. }
            | Op::RequestInProcess { .. } => true,
            // Original admitted effects and terminal/cancellation owners must
            // finish without waiting behind later reusable-context cleanup.
            Op::CommitMonitor { .. }
            | Op::CommitLink { .. }
            | Op::CommitNativeTimer { .. }
            | Op::HostedCallbackSendSource { .. }
            | Op::HostedCallbackCancelNativeTimer { .. }
            | Op::TerminateSelfSource { .. }
            | Op::BeginHostedExitSource { .. }
            | Op::CompleteHostedExitOwned
            | Op::SupervisedHostTaskStopped { .. }
            | Op::CancelProcessApply { .. }
            | Op::PrimitivePortConnectCompleted { .. }
            | Op::Service => false,
            #[cfg(feature = "beam")]
            Op::NativeChildReady { .. }
            | Op::PortHomeCompleted(_)
            | Op::ProcessInfoProbeCompleted(_)
            | Op::PortNameCompleted(_)
            | Op::ClassicBirthCompleted { .. } => false,
        };
        if !fenced || self.service_rust_host_cancellation(&subject) {
            return Some(op);
        }
        assert!(
            self.pending_selected_host_relationship.is_none(),
            "one retained effect owns the trusted FIFO"
        );
        self.pending_selected_host_relationship = Some(
            PendingSelectedHostRelationship::from_operation(Some(HostOp::Resident {
                subject,
                generation,
                op: Box::new(op),
            })),
        );
        None
    }
    pub(crate) fn defer_process_apply_until_idle(
        &mut self,
        caller: DreamPid,
        request: dreamvm_node_substrate::ProcessApplyRequest,
    ) -> Option<dreamvm_node_substrate::ProcessApplyRequest> {
        if self.service_rust_host_cancellation(&caller) {
            return Some(request);
        }
        assert!(self.pending_selected_host_relationship.is_none());
        self.pending_selected_host_relationship = Some(
            PendingSelectedHostRelationship::from_operation(Some(HostOp::ApplyInProcess {
                pid: caller,
                request,
            })),
        );
        None
    }
    pub(crate) fn finish_process_request_send(&mut self, caller: &DreamPid) {
        if let Some(mut request) = self.host_attachments.take_request(caller) {
            if matches!(
                request[0].phase,
                RequestPhase::Sending | RequestPhase::Publishing
            ) {
                request[0].phase = RequestPhase::Waiting;
            }
            if let Err(request) = self.host_attachments.restore_request(caller, request) {
                drop(request);
            }
            if let Some(directory) = self
                .state
                .pid_directory_handle()
                .directory_generation(caller)
            {
                self.accept_native_service_wake(caller, directory);
            }
        }
        #[cfg(not(feature = "beam"))]
        if let Some(mut group) = self.take_fiber_requests(caller) {
            if let Some(member) = group[0].members.iter_mut().flatten().find(|member| {
                matches!(
                    member.phase,
                    RequestPhase::Sending | RequestPhase::Publishing
                )
            }) {
                member.phase = RequestPhase::Waiting;
            }
            self.restore_fiber_requests(caller, group);
        }
    }

    #[cfg(not(feature = "beam"))]
    pub(crate) fn begin_process_request_send_publication(&mut self, caller: &DreamPid) -> bool {
        if let Some(mut storage) = self.host_attachments.take_request(caller) {
            let accepted = storage[0].begin_send_publication();
            if let Err(storage) = self.host_attachments.restore_request(caller, storage) {
                drop(storage);
            }
            return accepted;
        }
        if let Some(mut group) = self.take_fiber_requests(caller) {
            let accepted = group[0]
                .members
                .iter_mut()
                .flatten()
                .find(|member| {
                    matches!(
                        member.phase,
                        RequestPhase::Sending | RequestPhase::Publishing
                    )
                })
                .is_none_or(ResidentRequest::begin_send_publication);
            self.restore_fiber_requests(caller, group);
            return accepted;
        }
        true
    }

    #[cfg(feature = "beam")]
    pub(crate) fn process_request_send_may_publish(&mut self, caller: &DreamPid) -> bool {
        if let Some(storage) = self.host_attachments.take_request(caller) {
            let active = storage[0].may_publish_send();
            if let Err(storage) = self.host_attachments.restore_request(caller, storage) {
                drop(storage);
            }
            return active;
        }
        true
    }

    #[cfg(feature = "beam")]
    pub(crate) fn record_process_request_send_publication(&mut self, caller: &DreamPid) {
        if let Some(mut storage) = self.host_attachments.take_request(caller) {
            assert!(matches!(
                storage[0].phase,
                RequestPhase::Sending | RequestPhase::Publishing
            ));
            storage[0].phase = RequestPhase::Publishing;
            if let Err(storage) = self.host_attachments.restore_request(caller, storage) {
                drop(storage);
            }
        } else if let Some(mut group) = self.take_fiber_requests(caller) {
            if let Some(member) = group[0].members.iter_mut().flatten().find(|member| {
                matches!(
                    member.phase,
                    RequestPhase::Sending | RequestPhase::Publishing
                )
            }) {
                member.phase = RequestPhase::Publishing;
            }
            self.restore_fiber_requests(caller, group);
        }
    }

    fn withdraw_process_request_send(&mut self, caller: &DreamPid, reference: &DreamRef) -> bool {
        #[cfg(feature = "beam")]
        {
            if self
                .host_attachments
                .selected_send_identity()
                .is_some_and(|(pid, _, _)| &pid == caller)
            {
                let (_, _, _, pending) = self
                    .host_attachments
                    .take_selected_send()
                    .expect("same exact send head");
                if let Some(detach) = pending.detach_request() {
                    let session = self
                        .with_resident_mut(caller, |process| {
                            process.take_resident_send_source_detach(detach).ok()
                        })
                        .flatten();
                    if let Some(session) = session
                        && let Some(incident) = retire_selected_send_values(session)
                    {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
                if let Some(incident) = pending.retire_with_incident() {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return true;
            }
            let pending = self.with_beam_task_mut(caller, |task| {
                use crate::task::{PendingResidentMaterialization as Materialization, PendingResidentSend as Send, PendingResidentSendCompletion as Completion};
                let matches = match task.pending_resident_materialization.as_ref() {
                    Some(Materialization::Send(Send::NativeUnprepared { completion, .. }
                        | Send::NativePreparing { completion, .. } | Send::Prepared { completion, .. })) =>
                            matches!(completion, Completion::NativeRequest { reference: actual, .. } if actual == reference),
                    Some(Materialization::Send(Send::SourcesPrepared { preflight, .. }
                        | Send::NativeDetaching { preflight }
                        | Send::NativePaidProgress { preflight, .. })) =>
                            matches!(&preflight.completion, Completion::NativeRequest { reference: actual, .. } if actual == reference),
                    _ => false,
                };
                if matches { task.pending_resident_materialization.take() } else { None }
            }).flatten();
            if let Some(crate::task::PendingResidentMaterialization::Send(pending)) = pending {
                use crate::task::PendingResidentSend as Send;
                let detach = match &pending {
                    Send::NativeUnprepared { completion, .. }
                    | Send::NativePreparing { completion, .. }
                    | Send::Prepared { completion, .. } => completion.native_source_detach(),
                    Send::SourcesPrepared { preflight, .. }
                    | Send::NativeDetaching { preflight }
                    | Send::NativePaidProgress { preflight, .. } => {
                        preflight.completion.native_source_detach()
                    }
                    _ => None,
                };
                if let Some(detach) = detach {
                    let session = self
                        .with_resident_mut(caller, |process| {
                            process.take_resident_send_source_detach(detach).ok()
                        })
                        .flatten();
                    let Some(session) = session else {
                        self.with_beam_task_mut(caller, |task| {
                            assert!(
                                task.pending_resident_materialization
                                    .replace(crate::task::PendingResidentMaterialization::Send(
                                        pending
                                    ),)
                                    .is_none()
                            );
                        })
                        .expect("the original task retains the refused send");
                        return false;
                    };
                    if let Err(incident) = session.into_retirement().retire() {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
                if let Some(incident) = pending.retire_with_incident() {
                    crate::host_attachment::retire_panic_contained(incident);
                }
                return true;
            }
            false
        }
        #[cfg(not(feature = "beam"))]
        {
            let _ = reference;
            if self
                .pending_selected_off_vm_send
                .as_ref()
                .is_some_and(|pending| {
                    &pending.from == caller
                        && matches!(
                            pending.purpose,
                            PendingSelectedHostPublicationPurpose::NativeSend { .. }
                        )
                })
            {
                let pending = self
                    .pending_selected_off_vm_send
                    .take()
                    .expect("one original FIFO source");
                retire_request_source(pending);
                true
            } else {
                false
            }
        }
    }

    #[cfg(feature = "beam")]
    pub(crate) fn cancel_unpublished_fiber_request_send(&mut self, caller: &DreamPid) -> bool {
        let Some(mut group) = self.take_fiber_requests(caller) else {
            return false;
        };
        let mut cancelled = false;
        if let Some(member) = group[0].members.iter_mut().flatten().find(|member| {
            member.phase == RequestPhase::Sending
                && (member.control.is_cancelled() || member.expired())
        }) && self.withdraw_process_request_send(caller, &member.reference)
        {
            member.phase = RequestPhase::Waiting;
            cancelled = true;
        }
        self.restore_fiber_requests(caller, group);
        if cancelled {
            self.nominate_fiber_request_work(caller);
        }
        cancelled
    }

    pub(crate) fn apply_process_request(
        &mut self,
        caller: DreamPid,
        request: ProcessRequestStorage,
    ) {
        if let Some(request) = self.accept_process_request(caller.clone(), request) {
            assert!(
                self.pending_selected_host_relationship.is_none(),
                "one trusted FIFO head owns admission"
            );
            self.pending_selected_host_relationship = Some(
                PendingSelectedHostRelationship::from_operation(Some(HostOp::RequestInProcess {
                    pid: caller,
                    request,
                })),
            );
        }
    }
    /// Bounded request-only progress, also usable at a retained send head.
    /// The second result preserves an explicit capacity/detach retry even if
    /// the Process has not yet installed a detach holder.
    pub(crate) fn service_process_request(&mut self, caller: &DreamPid) -> (bool, bool, usize) {
        let mut progressed = false;
        let mut work_performed = 0usize;
        for _ in 0..REQUEST_SERVICE_WORK {
            if work_performed >= REQUEST_SERVICE_WORK {
                return (
                    progressed || work_performed != 0,
                    self.host_attachments.request_pending(caller),
                    work_performed,
                );
            }
            let Some(mut storage) = self.host_attachments.take_request(caller) else {
                return (progressed, false, work_performed);
            };
            let step =
                self.step_process_request(caller, &mut storage[0], true, &mut work_performed);
            if matches!(step, RequestStep::Complete) {
                let [request] = *storage;
                request.complete();
                if let Some(directory) = self
                    .state
                    .pid_directory_handle()
                    .directory_generation(caller)
                {
                    self.accept_native_service_wake(caller, directory);
                }
            } else if let Err(request) = self.host_attachments.restore_request(caller, storage) {
                drop(request);
            }
            match step {
                RequestStep::Advanced | RequestStep::Complete => progressed = true,
                RequestStep::Waiting => {
                    return (progressed || work_performed != 0, false, work_performed);
                }
                RequestStep::Retry => {
                    return (progressed || work_performed != 0, true, work_performed);
                }
            }
        }
        (
            progressed || work_performed != 0,
            self.host_attachments.request_pending(caller),
            work_performed,
        )
    }

    /// A fan-out supplies matches from its one grouped ref scan. All homes
    /// retain this same matched source, trace, deadline and cleanup transition.
    fn step_process_request(
        &mut self,
        caller: &DreamPid,
        request: &mut ResidentRequest,
        scan_waiting: bool,
        work_performed: &mut usize,
    ) -> RequestStep {
        assert_eq!(
            request.generation,
            request.control.generation(),
            "one exact request owns its cancellation receipt"
        );
        if !self.resident_is_alive(caller) {
            return RequestStep::Complete;
        }
        if !self.settle_request_receive_trace(caller, request) {
            return RequestStep::Retry;
        }
        if let Some((message, kind)) = request.matched.take() {
            return match request_message_outcome(message, kind) {
                Ok(outcome) => {
                    if request.outcome.is_none()
                        || matches!(request.outcome, Some(Err(ProcessCallError::Timeout)))
                    {
                        request.outcome = Some(outcome);
                    } else {
                        retire_request_source(outcome);
                    }
                    if request.phase != RequestPhase::Cleanup {
                        self.retire_request_monitor(caller, request);
                    }
                    RequestStep::Advanced
                }
                Err(message) => {
                    request.matched = Some((message, kind));
                    RequestStep::Retry
                }
            };
        }
        match request.phase {
            RequestPhase::Admission => {
                unreachable!("unpublished request remains at its HostOp head")
            }
            RequestPhase::Sending if request.control.is_cancelled() || request.expired() => {
                if self.withdraw_process_request_send(caller, &request.reference) {
                    request.phase = RequestPhase::Waiting;
                    RequestStep::Advanced
                } else {
                    RequestStep::Waiting
                }
            }
            // A source can be temporarily withdrawn during preparation. Only
            // its explicit send terminal advances this phase after publication.
            RequestPhase::Sending | RequestPhase::Publishing => RequestStep::Waiting,
            RequestPhase::Waiting if request.control.is_cancelled() || request.expired() => {
                let retirement = self.with_resident_mut(caller, |process| {
                    process
                        .resident_native_mailbox_detach_request()
                        .and_then(|detach| process.cancel_resident_native_mailbox_detach(detach))
                });
                if let Some(retirement) = retirement.flatten()
                    && let Err(payload) = retirement.retire()
                {
                    crate::host_attachment::retire_panic_contained(payload);
                }
                request.outcome = Some(Err(if request.control.is_cancelled() {
                    ProcessCallError::Closed
                } else {
                    ProcessCallError::Timeout
                }));
                self.retire_request_monitor(caller, request);
                RequestStep::Advanced
            }
            RequestPhase::Waiting if !scan_waiting => RequestStep::Waiting,
            RequestPhase::Waiting | RequestPhase::Cleanup => {
                let budget = REQUEST_SERVICE_WORK.saturating_sub(*work_performed);
                let taken = self.take_process_request_message(caller, request, budget);
                *work_performed = work_performed.saturating_add(taken.work_performed);
                match taken.result {
                    Ok(Some((message, _, kind, token))) => {
                        if let Some(token) = token {
                            request.receive_trace = Some(crate::host_attachment::PendingSelectedNativeReceiveSettlement::Native(
                            dreamvm_rust_process::SelectedNativeReceiveTrace::new(message.clone(), token)));
                        }
                        request.matched = Some((message, kind));
                        RequestStep::Advanced
                    }
                    Ok(None) if request.phase == RequestPhase::Cleanup => {
                        if self
                            .with_resident(caller, |process| {
                                process.native_request_cleanup_has_deferred()
                            })
                            .unwrap_or(false)
                        {
                            RequestStep::Retry
                        } else {
                            self.with_resident_mut(caller, |process| {
                                process.finish_native_request_cleanup()
                            });
                            RequestStep::Complete
                        }
                    }
                    Ok(None) => RequestStep::Waiting,
                    Err(dreamvm_process::ResidentNativeMailboxTakeFailure::Term(error)) => {
                        panic!("an admitted request retains its valid mailbox term: {error:?}")
                    }
                    Err(dreamvm_process::ResidentNativeMailboxTakeFailure::Projection(error)) => {
                        panic!(
                            "an admitted request retains its valid mailbox projection: {error:?}"
                        )
                    }
                    Err(_) => RequestStep::Retry,
                }
            }
        }
    }

    fn take_process_request_message(
        &mut self,
        caller: &DreamPid,
        request: &ResidentRequest,
        budget: usize,
    ) -> dreamvm_process::ResidentNativeMailboxTakeOutcome<
        Option<dreamvm_process::ResidentNativeOwnedMatch>,
    > {
        self.take_process_request_messages(
            caller,
            std::slice::from_ref(&request.reference),
            request.phase == RequestPhase::Cleanup,
            budget,
        )
    }

    fn take_process_request_messages(
        &mut self,
        caller: &DreamPid,
        refs: &[DreamRef],
        cleanup: bool,
        budget: usize,
    ) -> dreamvm_process::ResidentNativeMailboxTakeOutcome<
        Option<dreamvm_process::ResidentNativeOwnedMatch>,
    > {
        // A matched request selects at most the payload and its live label.
        // Leave room for that indivisible source admission before opening the
        // resident loan, including when a previous match spent this turn.
        if budget < 2 {
            return dreamvm_process::ResidentNativeMailboxTakeOutcome {
                work_performed: 0,
                result: Err(dreamvm_process::ResidentNativeMailboxTakeFailure::Pending),
            };
        }
        let Some(mut lease) = self
            .residents
            .lease_pid(caller)
            .expect("request uses its exact resident home")
        else {
            return dreamvm_process::ResidentNativeMailboxTakeOutcome {
                work_performed: 0,
                result: Ok(None),
            };
        };
        let mut detach_retirement = None;
        let result = lease.with_exact_resident(|mut resident, mut heap_scope| {
            let terms = dreamvm_process::ProcessTermContext::new(&mut heap_scope);
            if cleanup {
                terms.take_native_request_cleanup_matching_owned_with_kind(
                    resident.process_mut(),
                    self.state.term_domain_lease(),
                    refs,
                    budget,
                    &mut detach_retirement,
                )
            } else {
                terms.take_native_request_matching_owned_with_kind(
                    resident.process_mut(),
                    self.state.term_domain_lease(),
                    refs,
                    budget,
                    &mut detach_retirement,
                )
            }
        });
        lease.finish_parked();
        if let Some(retirement) = detach_retirement
            && let Err(payload) = retirement.retire()
        {
            crate::host_attachment::retire_panic_contained(payload);
        }
        dreamvm_process::ResidentNativeMailboxTakeOutcome {
            work_performed: result.work_performed,
            result: result.result,
        }
    }

    fn settle_request_receive_trace(
        &mut self,
        caller: &DreamPid,
        request: &mut ResidentRequest,
    ) -> bool {
        #[cfg(not(feature = "beam"))]
        let _ = caller;
        use crate::host_attachment::PendingSelectedNativeReceiveSettlement as Pending;
        let Some(pending) = request.receive_trace.take() else {
            return true;
        };
        let (tracer, recipe) = match pending {
            Pending::Native(trace) => {
                #[cfg(not(feature = "beam"))]
                {
                    retire_request_source(trace);
                    return true;
                }
                #[cfg(feature = "beam")]
                {
                    let Some(vm) = self.vm_registries.as_deref() else {
                        request.receive_trace = Some(Pending::Native(trace));
                        return false;
                    };
                    let (message, token) = trace.into_parts();
                    let Some(event) = dreamvm_bif_erlang::seq_trace::prepare_selected_receive_event(
                        vm, caller, message, token,
                    ) else {
                        return true;
                    };
                    event
                }
            }
            Pending::Recipe { tracer, recipe } => (tracer, recipe),
        };
        let route = match self.state.prepare_resident_delivery_route(&tracer) {
            Ok(Some(route)) => route,
            Ok(None) => {
                retire_request_source(recipe);
                return true;
            }
            Err(()) => {
                request.receive_trace = Some(Pending::Recipe { tracer, recipe });
                return false;
            }
        };
        let delivery = match route.prepare_seq_trace_receive(recipe) {
            Ok(delivery) => delivery,
            Err(error) => {
                request.receive_trace = Some(Pending::Recipe {
                    tracer,
                    recipe: error.into_recipe(),
                });
                return false;
            }
        };
        if let Err(incident) = self.with_resident_owner(|owner| {
            dreamvm_process::commit_prepared_resident_signal_delivery(owner, delivery)
        }) {
            crate::host_attachment::retire_panic_contained(incident);
        }
        true
    }

    /// Accept at the existing trusted HostOp head. A retry returns the exact
    /// original envelope; no alias or monitor is visible before this tail.
    pub(crate) fn accept_process_request(
        &mut self,
        caller: DreamPid,
        request: ProcessRequestStorage,
    ) -> Option<ProcessRequestStorage> {
        let request_ref = request.request();
        let Some(directory) = self
            .state
            .pid_directory_handle()
            .directory_generation(&caller)
        else {
            request.reject(ProcessCallError::Closed);
            return None;
        };
        let fiber_index = self.fiber_request_admission_index(&caller, request_ref);
        let host_home = self
            .host_attachments
            .request_slot_available(&caller, directory);
        if request_ref.generation != request_ref.control.generation()
            || request_ref
                .reference
                .local_parts(self.state.identity_domain())
                .is_none()
            || (!host_home && fiber_index.is_none())
        {
            request.reject(ProcessCallError::Closed);
            return None;
        }
        if fiber_index.is_some() {
            #[cfg(feature = "beam")]
            let available = self
                .with_beam_task_mut(&caller, |task| {
                    task.pending_resident_materialization.is_none()
                })
                .unwrap_or(false);
            #[cfg(not(feature = "beam"))]
            let available = self.pending_selected_off_vm_send.is_none();
            if !available {
                return Some(request);
            }
        }
        if request_ref.control.is_cancelled() {
            request.reject(ProcessCallError::Closed);
            return None;
        }
        if request_ref
            .deadline
            .is_some_and(|deadline| std::time::Instant::now() >= deadline)
        {
            request.reject(ProcessCallError::Timeout);
            return None;
        }
        let target = match self.resolve_request_target(&caller, &request_ref.destination) {
            Ok(target) => target,
            Err(error) => {
                request.reject(error);
                return None;
            }
        };
        if let RequestTarget::Local { pid, .. } = &target
            && self.home_is_local(pid)
            && !self.resident_is_alive_observed(pid)
        {
            request.reject(ProcessCallError::ServerDown(OwnedTerm::portable_atom(
                erly_symbols::Atom::known("noproc"),
            )));
            return None;
        }
        let mut storage = Vec::new();
        if fiber_index.is_none()
            && (storage.try_reserve_exact(1).is_err() || storage.capacity() != 1)
        {
            return Some(request);
        }
        // Host send transport retains the sealed recipe in one cold holder.
        // Admit it before relationships become visible; refusal preserves the
        // exact request at the FIFO head. BEAM Fiber restores directly below.
        let mut recipe_storage = Vec::new();
        if (fiber_index.is_none() || !cfg!(feature = "beam"))
            && (recipe_storage.try_reserve_exact(1).is_err() || recipe_storage.capacity() != 1)
        {
            return Some(request);
        }
        // Request retirement owns a finite Inbox prefix. Reserve its existing
        // lazy receive-table storage before the alias or monitor can publish;
        // refusal leaves this exact request at the FIFO head.
        let cleanup_storage = self.with_resident_mut(&caller, |process| {
            process.inbox.try_reserve_native_request_cleanup_frontier()
        });
        if !matches!(cleanup_storage, Some(Ok(()))) {
            return Some(request);
        }
        let alias = match self
            .state
            .reserve_selected_process_alias(request_ref.reference.clone(), caller.clone())
        {
            Ok(alias) => alias,
            Err(_) => return Some(request),
        };
        let mut monitor =
            match self.prepare_request_monitor(&caller, &request_ref.reference, &target) {
                Ok(monitor) => monitor,
                Err(()) => return Some(request),
            };
        if request_ref.control.is_cancelled()
            || request_ref
                .deadline
                .is_some_and(|deadline| std::time::Instant::now() >= deadline)
        {
            drop(alias);
            retire_request_source(monitor);
            let error = if request_ref.control.is_cancelled() {
                ProcessCallError::Closed
            } else {
                ProcessCallError::Timeout
            };
            request.reject(error);
            return None;
        }
        let established =
            self.commit_request_monitor(&caller, &request_ref.reference, &target, &mut monitor);
        let request = request.take();
        let mut pending = ResidentRequest::new(request);
        pending.target = Some(target);
        pending.monitor = Some(monitor);
        if !established {
            drop(alias);
            pending.outcome = Some(Err(ProcessCallError::ServerDown(OwnedTerm::portable_atom(
                erly_symbols::Atom::known("noproc"),
            ))));
            self.retire_request_monitor(&caller, &mut pending);
        } else {
            if !alias.commit() {
                pending.outcome = Some(Err(ProcessCallError::Closed));
                self.retire_request_monitor(&caller, &mut pending);
            } else {
                self.with_resident_mut(&caller, |process| {
                    process
                        .rare_mut()
                        .alias_monitors_out
                        .insert(pending.reference.clone(), AliasMonitorMode::Demonitor);
                });
                pending.phase = RequestPhase::Sending;
            }
        }
        let destination = pending
            .destination
            .take()
            .expect("one resolved request destination");
        // Bind local names to the process selected by this monitor admission;
        // a later registration change cannot redirect the accepted request.
        let destination = match pending.target.as_ref() {
            Some(RequestTarget::Local { pid, .. }) => SendDest::LocalPid(pid.clone()),
            _ => destination,
        };
        let source = if pending.phase == RequestPhase::Sending {
            pending.source.take()
        } else {
            None
        };
        #[cfg(feature = "beam")]
        let reference = pending.reference.clone();
        if let Some(index) = fiber_index {
            let Some(mut group) = self.take_fiber_requests(&caller) else {
                drop(pending);
                retire_request_source(source);
                return None;
            };
            assert!(group[0].members[index].replace(pending).is_none());
            self.restore_fiber_requests(&caller, group);
        } else {
            storage.push(pending);
            let pending: ResidentRequestBox = storage
                .into_boxed_slice()
                .try_into()
                .ok()
                .expect("one preadmitted request owner");
            if let Err(pending) = self
                .host_attachments
                .install_request(&caller, directory, pending)
            {
                // Terminal teardown owns revocation if the home vanished.
                drop(pending);
                retire_request_source(source);
                return None;
            }
        }
        let into_host_source = |source| {
            recipe_storage.push(source);
            let source = recipe_storage
                .into_boxed_slice()
                .try_into()
                .ok()
                .expect("one preadmitted request recipe holder");
            SelectedHostSendSource::from_recipe_transfer(source)
        };
        if let Some(source) = source {
            if fiber_index.is_some() {
                #[cfg(feature = "beam")]
                {
                    use crate::task::{
                        PendingNativeResidentSendSource, PendingResidentMaterialization,
                        PendingResidentSend, PendingResidentSendCompletion,
                        PendingResidentSendTarget,
                    };
                    let target = match destination {
                        SendDest::LocalPid(pid) | SendDest::RemotePid(pid) => {
                            PendingResidentSendTarget::Pid(pid)
                        }
                        SendDest::RemoteName { node, name } => {
                            PendingResidentSendTarget::RemoteRegistered {
                                name: self
                                    .atom_table
                                    .intern(name.as_str())
                                    .expect("request destination name was admitted"),
                                node: self
                                    .atom_table
                                    .intern(node.as_atom().as_str())
                                    .expect("request destination node was admitted"),
                            }
                        }
                        _ => unreachable!(
                            "request admission resolves local names and rejects aliases"
                        ),
                    };
                    self.with_beam_task_mut(&caller, |task| {
                        assert!(
                            task.pending_resident_materialization
                                .replace(PendingResidentMaterialization::Send(
                                    PendingResidentSend::NativeUnprepared {
                                        target,
                                        source: PendingNativeResidentSendSource::Encode(
                                            source.restore()
                                        ),
                                        completion: PendingResidentSendCompletion::NativeRequest {
                                            reference,
                                            source_detach: None
                                        },
                                    }
                                ))
                                .is_none()
                        );
                    });
                }
                #[cfg(not(feature = "beam"))]
                self.accept_selected_native_host_send(
                    caller.clone(),
                    None,
                    destination,
                    into_host_source(source),
                );
            } else {
                self.accept_selected_rust_host_send_source(
                    caller.clone(),
                    directory,
                    destination,
                    into_host_source(source),
                );
            }
        }
        if fiber_index.is_some() {
            self.nominate_fiber_request_work(&caller);
        } else {
            self.accept_native_service_wake(&caller, directory);
        }
        None
    }

    /// The route capability is the actual installed consumer, not node naming.
    fn request_remote_transport_available(&self) -> bool {
        #[cfg(feature = "beam")]
        {
            self.dist_outbox_publisher.is_some()
        }
        #[cfg(not(feature = "beam"))]
        {
            false
        }
    }

    fn resolve_request_target(
        &self,
        caller: &DreamPid,
        destination: &SendDest,
    ) -> Result<RequestTarget, ProcessCallError> {
        let local_pid = |pid: DreamPid, name| {
            if &pid == caller {
                Err(ProcessCallError::CallingSelf)
            } else {
                Ok(RequestTarget::Local { pid, name })
            }
        };
        let local_name = |name: &erly_symbols::Atom| {
            // Registry lookup compares canonical identity only. Retained
            // monitor fields below use actual admitted dispatch indices.
            let key = AtomIndex::pack(name.clone(), 0, 0);
            match self.state.whereis_name(&key) {
                Some(RegName::Pid(pid)) if &pid == caller => Err(ProcessCallError::CallingSelf),
                Some(RegName::Pid(pid)) => {
                    let name = self
                        .atom_table
                        .intern(name.as_str())
                        .map_err(|_| ProcessCallError::EncodingUnavailable)?;
                    self.atom_table
                        .intern(self.state.local_node().as_str())
                        .map_err(|_| ProcessCallError::EncodingUnavailable)?;
                    local_pid(pid, Some(name))
                }
                _ => Err(ProcessCallError::ServerDown(OwnedTerm::portable_atom(
                    erly_symbols::Atom::known("noproc"),
                ))),
            }
        };
        match destination {
            SendDest::LocalPid(pid) | SendDest::RemotePid(pid)
                if pid.local_parts(self.state.identity_domain()).is_some() =>
            {
                local_pid(pid.clone(), None)
            }
            SendDest::LocalName(name) => local_name(name),
            SendDest::RemoteName { name, node } if self.state.is_local_node(node.as_atom()) => {
                local_name(name)
            }
            SendDest::LocalPid(pid) | SendDest::RemotePid(pid)
                if self.request_remote_transport_available() =>
            {
                Ok(RequestTarget::Remote(DistMonitorTarget::Pid(pid.clone())))
            }
            SendDest::RemoteName { node, name } if self.request_remote_transport_available() => {
                self.atom_table
                    .intern(name.as_str())
                    .map_err(|_| ProcessCallError::EncodingUnavailable)?;
                self.atom_table
                    .intern(node.as_atom().as_str())
                    .map_err(|_| ProcessCallError::EncodingUnavailable)?;
                Ok(RequestTarget::Remote(DistMonitorTarget::Name {
                    name: name.clone(),
                    node: node.as_atom().clone(),
                }))
            }
            _ => Err(ProcessCallError::Unroutable(UnroutableDest)),
        }
    }

    /// Reserve both monitor halves and the exact teardown before publication.
    fn prepare_request_monitor(
        &mut self,
        caller: &DreamPid,
        reference: &DreamRef,
        target: &RequestTarget,
    ) -> Result<RequestMonitor, ()> {
        let origin = self.with_resident_mut(caller, |process| {
            process.try_reserve_selected_alias_monitor_origin()
        });
        if !matches!(origin, Some(Ok(()))) {
            return Err(());
        }
        match target {
            RequestTarget::Local { pid, name } if self.home_is_local(pid) => {
                match self.with_resident_mut(pid, |process| {
                    process.try_reserve_selected_process_monitor_target(name.is_some())
                }) {
                    Some(Ok(())) => Ok(RequestMonitor::Local),
                    _ => Err(()),
                }
            }
            RequestTarget::Local { pid, name } => {
                // Admit retained monitor and cleanup custody before preparing
                // either delivery or publishing either relationship half.
                let mut storage = Vec::new();
                if storage.try_reserve_exact(1).is_err() || storage.capacity() != 1 {
                    return Err(());
                }
                let monitor = self
                    .state
                    .prepare_resident_delivery_route(pid)?
                    .ok_or(())?
                    .prepare_process_monitor_with_name(
                        reference.clone(),
                        caller.clone(),
                        name.clone(),
                    )?;
                let demonitor = self
                    .state
                    .prepare_resident_delivery_route(pid)?
                    .ok_or(())?
                    .prepare_process_demonitor(reference.clone())?;
                storage.push(RoutedRequestMonitor {
                    monitor: Some(monitor),
                    demonitor: Some(demonitor),
                });
                let storage = storage
                    .into_boxed_slice()
                    .try_into()
                    .ok()
                    .expect("one preadmitted routed request monitor");
                Ok(RequestMonitor::Routed(storage))
            }
            RequestTarget::Remote(target) => {
                let monitor = self
                    .state
                    .prepare_selected_dist_monitor(PendingDistMonitor {
                        watcher: caller.clone(),
                        target: target.clone(),
                        ref_: reference.clone(),
                        connection_epoch: None,
                    })
                    .map_err(|_| ())?;
                let demonitor = self
                    .state
                    .prepare_selected_dist_demonitor(PendingDistDemonitor {
                        watcher: caller.clone(),
                        target: target.clone(),
                        ref_: reference.clone(),
                    })
                    .map_err(|_| ())?;
                Ok(RequestMonitor::Remote {
                    monitor: Some(monitor),
                    demonitor: Some(demonitor),
                })
            }
        }
    }

    fn commit_request_monitor(
        &mut self,
        caller: &DreamPid,
        reference: &DreamRef,
        target: &RequestTarget,
        monitor: &mut RequestMonitor,
    ) -> bool {
        match (target, monitor) {
            (RequestTarget::Local { pid, name }, RequestMonitor::Local) => self
                .with_resident_owner(|owner| {
                    ResidentCallbackContext::monitor(
                        owner,
                        caller,
                        pid,
                        reference.clone(),
                        name.clone(),
                    )
                    .is_some()
                }),
            (RequestTarget::Local { pid, name }, RequestMonitor::Routed(routed)) => {
                let local_node = self
                    .atom_table
                    .intern(self.state.local_node().as_str())
                    .expect("request destination admission retains its local node atom");
                self.with_resident_mut(caller, |process| match name {
                    Some(name) => process.commit_selected_local_name_monitor_origin(
                        reference.clone(),
                        name.clone(),
                        local_node,
                        pid.clone(),
                    ),
                    None => process
                        .commit_selected_process_monitor_origin(reference.clone(), pid.clone()),
                });
                self.with_resident_owner(|owner| {
                    dreamvm_process::commit_prepared_resident_signal_delivery(
                        owner,
                        routed[0].monitor.take().expect("one admitted monitor"),
                    )
                })
                .unwrap_or_else(|incident| {
                    crate::host_attachment::retire_panic_contained(incident);
                    false
                })
            }
            (RequestTarget::Remote(target), RequestMonitor::Remote { monitor, .. }) => {
                match target {
                    DistMonitorTarget::Pid(pid) => {
                        self.with_resident_mut(caller, |process| {
                            process.commit_selected_process_monitor_origin(
                                reference.clone(),
                                pid.clone(),
                            )
                        });
                    }
                    DistMonitorTarget::Name { name, node } => {
                        let name = self
                            .atom_table
                            .intern(name.as_str())
                            .expect("request destination admission retains its name atom");
                        let node = self
                            .atom_table
                            .intern(node.as_str())
                            .expect("request destination admission retains its node atom");
                        self.with_resident_mut(caller, |process| {
                            process.commit_selected_process_name_monitor_origin(
                                reference.clone(),
                                name,
                                node,
                            )
                        });
                    }
                }
                self.state.commit_selected_dist_monitor(
                    monitor.take().expect("one admitted remote monitor"),
                );
                true
            }
            _ => unreachable!("one request retains its exact monitor target"),
        }
    }

    /// Alias shutdown linearizes before the fixed receive prefix is captured.
    /// The original Name target remains in the reserved remote demonitor.
    fn retire_request_monitor(&mut self, caller: &DreamPid, request: &mut ResidentRequest) {
        self.state.remove_alias(&request.reference);
        let active = self
            .with_resident(caller, |process| {
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.monitors_out.contains_key(&request.reference))
            })
            .unwrap_or(false);
        if let Some(monitor) = request.monitor.as_mut() {
            match monitor {
                RequestMonitor::Local => {
                    if let Some(RequestTarget::Local { pid, .. }) = request.target.as_ref() {
                        self.with_resident_owner(|owner| {
                            ResidentCallbackContext::commit_selected_process_demonitor(
                                owner,
                                caller,
                                Some(pid),
                                &request.reference,
                            )
                        });
                    }
                }
                RequestMonitor::Routed(routed) => {
                    let RoutedRequestMonitor { monitor, demonitor } = &mut routed[0];
                    if active
                        && monitor.is_none()
                        && let Some(delivery) = demonitor.take()
                        && let Err(incident) = self.with_resident_owner(|owner| {
                            dreamvm_process::commit_prepared_resident_signal_delivery(
                                owner, delivery,
                            )
                        })
                    {
                        crate::host_attachment::retire_panic_contained(incident);
                    }
                }
                RequestMonitor::Remote { monitor, demonitor } => {
                    if active
                        && monitor.is_none()
                        && let Some(demonitor) = demonitor.take()
                    {
                        self.state.commit_selected_dist_demonitor(demonitor);
                    }
                }
            }
        }
        self.with_resident_mut(caller, |process| {
            process.commit_selected_process_demonitor_origin(&request.reference);
            process.flush_selected_materialized_monitor_messages(&request.reference);
            process.begin_native_request_cleanup();
        });
        request.monitor = None;
        request.phase = RequestPhase::Cleanup;
    }
}

#[cfg(all(test, not(feature = "beam")))]
#[path = "process_request_tests.rs"]
mod tests;

#[cfg(all(test, feature = "beam"))]
#[path = "process_request_trace_tests.rs"]
mod trace_tests;
