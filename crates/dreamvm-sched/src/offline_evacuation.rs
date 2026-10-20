//! Original normal-scheduler online request and completion custody.
//!
//! The VM registry remains the sole reported online count. This owner retains
//! only queued requests and their physical-home acknowledgements. Requesters
//! must install their original call completion before publishing a request.

use dreamvm_resources::cross_sched::{
    CrossSchedSignal, PreparedOwnedBatch, SchedulerOnlineOperationIdentity, Sender,
};
use dreamvm_resources::scheduler_doorbell::SchedulerDoorbell;
use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

/// One source-free completion, retained by the issuing original Task.
pub(crate) struct SchedulerOnlineCompletion {
    receiver: mpsc::Receiver<usize>,
    identity: SchedulerOnlineOperationIdentity,
}

impl SchedulerOnlineCompletion {
    pub(crate) fn poll(&mut self) -> Result<Option<usize>, mpsc::error::TryRecvError> {
        match self.receiver.try_recv() {
            Ok(previous) => Ok(Some(previous)),
            Err(mpsc::error::TryRecvError::Empty) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

struct Request {
    target: usize,
    reply: Option<mpsc::OwnedPermit<usize>>,
    wake_home: usize,
    wake_sender: Sender<CrossSchedSignal>,
    wake_batch: Option<PreparedOwnedBatch<CrossSchedSignal>>,
    identity: SchedulerOnlineOperationIdentity,
    acknowledged: Box<[bool]>,
    remaining: usize,
}

struct ActiveRequest {
    request: Request,
    previous: usize,
}

struct Requests {
    active: Option<ActiveRequest>,
    queued: VecDeque<Request>,
    reserved: usize,
}

/// The scheduler set's single normal-online transition owner.
pub(crate) struct SchedulerOnlineTransitions {
    requests: Mutex<Requests>,
    vm: Arc<dreamvm_bif_erlang::vm_registries::VmRegistries>,
    wakes: Box<[Arc<tokio::sync::Notify>]>,
    doorbells: Arc<crate::environment::SchedulerDoorbells>,
}

/// Exact currently active request observation; it owns no execution authority.
pub(crate) struct SchedulerOnlineHomeRequest {
    target: usize,
    identity: SchedulerOnlineOperationIdentity,
}

impl SchedulerOnlineHomeRequest {
    pub(crate) fn target(&self) -> usize {
        self.target
    }
}

/// Preadmitted original request, published only after caller custody is seated.
pub(crate) struct PreparedSchedulerOnlineRequest {
    owner: Arc<SchedulerOnlineTransitions>,
    request: Option<Request>,
}

impl Drop for PreparedSchedulerOnlineRequest {
    fn drop(&mut self) {
        if self.request.is_some() {
            let mut requests = self
                .owner
                .requests
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            requests.reserved -= 1;
        }
    }
}

impl SchedulerOnlineTransitions {
    pub(crate) fn new(
        vm: Arc<dreamvm_bif_erlang::vm_registries::VmRegistries>,
        wakes: Box<[Arc<tokio::sync::Notify>]>,
        doorbells: Arc<crate::environment::SchedulerDoorbells>,
    ) -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::new(Requests {
                active: None,
                queued: VecDeque::new(),
                reserved: 0,
            }),
            vm,
            wakes,
            doorbells,
        })
    }

    fn activate_count(&self, target: usize) -> usize {
        let previous = self.vm.online_schedulers.load(Ordering::Relaxed);
        let total = self.vm.total_schedulers.load(Ordering::Relaxed);
        let dirty_total = self.vm.dirty_cpu_schedulers.load(Ordering::Relaxed);
        let dirty_online = self.vm.dirty_cpu_schedulers_online.load(Ordering::Relaxed);
        let total_pct = dirty_total * 100 / total;
        let online_pct = target * total_pct / previous.max(1);
        let adjusted = (dirty_online * online_pct / 100)
            .max(1)
            .min(dirty_total)
            .min(target);
        self.vm.online_schedulers.store(target, Ordering::Release);
        self.vm
            .dirty_cpu_schedulers_online
            .store(adjusted, Ordering::Relaxed);
        self.vm.runtime_metrics.set_dirty_cpu_online(adjusted);
        previous
    }

    /// Reserve every physical ACK and queue slot before original call mutation.
    pub(crate) fn prepare(
        self: &Arc<Self>,
        target: usize,
        state: &dreamvm_process::ProcessState,
        requester: &dreamvm_term::Pid,
    ) -> Result<(PreparedSchedulerOnlineRequest, SchedulerOnlineCompletion), ()> {
        if target == 0 || target > self.wakes.len() {
            return Err(());
        }
        let mut acknowledged = Vec::new();
        acknowledged
            .try_reserve_exact(self.wakes.len())
            .map_err(|_| ())?;
        acknowledged.resize(self.wakes.len(), false);
        let (sender, receiver) = mpsc::channel(1);
        let reply = sender.try_reserve_owned().map_err(|_| ())?;
        let identity = SchedulerOnlineOperationIdentity::new();
        let (wake_home, wake_sender, wake_batch) =
            state.prepare_scheduler_online_completion(requester, identity.clone())?;
        let remaining = acknowledged.len();
        let request = Request {
            target,
            reply: Some(reply),
            wake_home,
            wake_sender,
            wake_batch: Some(wake_batch),
            identity: identity.clone(),
            acknowledged: acknowledged.into_boxed_slice(),
            remaining,
        };
        let mut requests = self.requests.lock().unwrap_or_else(|e| e.into_inner());
        let needed = requests.reserved.checked_add(1).ok_or(())?;
        requests.queued.try_reserve(needed).map_err(|_| ())?;
        requests.reserved = needed;
        drop(requests);
        Ok((
            PreparedSchedulerOnlineRequest {
                owner: Arc::clone(self),
                request: Some(request),
            },
            SchedulerOnlineCompletion { receiver, identity },
        ))
    }

    pub(crate) fn has_pending_request(&self) -> bool {
        let requests = self.requests.lock().unwrap_or_else(|e| e.into_inner());
        requests.active.is_some() || !requests.queued.is_empty() || requests.reserved != 0
    }

    /// Lend this home's exact request outside every active execution loan.
    pub(crate) fn home_request(&self, home: usize) -> Option<SchedulerOnlineHomeRequest> {
        let requests = self.requests.lock().unwrap_or_else(|e| e.into_inner());
        let active = requests.active.as_ref()?;
        if *active.request.acknowledged.get(home)?
            && !(active.request.remaining == 0 && home == active.request.wake_home)
        {
            return None;
        }
        Some(SchedulerOnlineHomeRequest {
            target: active.request.target,
            identity: active.request.identity.clone(),
        })
    }

    /// Join only the current original request after this home's real evacuation.
    ///
    /// The caller has finished its open slot, transferred every unbound owner,
    /// and retained explicitly bound offline owners suspended. Queue admission
    /// and transfer offers alone do not satisfy this acknowledgement.
    pub(crate) fn acknowledge_home(
        &self,
        home: usize,
        observation: SchedulerOnlineHomeRequest,
    ) -> Result<(), SchedulerOnlineHomeRequest> {
        let _setter = self.vm.system_flags.lock_selected_setter();
        let mut requests = self.requests.lock().unwrap_or_else(|e| e.into_inner());
        let Some(active) = requests.active.as_mut() else {
            return Err(observation);
        };
        if active.request.target != observation.target
            || !active
                .request
                .identity
                .same_operation(&observation.identity)
        {
            return Err(observation);
        }
        let Some(acknowledged) = active.request.acknowledged.get_mut(home) else {
            return Err(observation);
        };
        if !*acknowledged {
            *acknowledged = true;
            active.request.remaining -= 1;
        }
        if active.request.remaining != 0 {
            return Ok(());
        }
        // Publish the original result before its exact control becomes visible.
        // A refused control remains in this original request; a later original
        // home drain retries admission without sending the result twice.
        if let Some(reply) = active.request.reply.take() {
            drop(reply.send(active.previous));
        }
        if let Some(batch) = active.request.wake_batch.take()
            && let Err(batch) = active.request.wake_sender.commit_prepared(batch)
        {
            active.request.wake_batch = Some(batch);
            return Err(observation);
        }
        let completed = requests
            .active
            .take()
            .expect("all ACKs retain their request");
        if let Some(next) = requests.queued.pop_front() {
            let previous = self.activate_count(next.target);
            requests.active = Some(ActiveRequest {
                request: next,
                previous,
            });
        }
        drop(requests);
        // A dead requester does not roll back an already completed VM change.
        drop(completed);
        self.doorbells.ring_all();
        Ok(())
    }
}

impl PreparedSchedulerOnlineRequest {
    /// Publish the count as OTP does, then await actual physical completion.
    pub(crate) fn publish(mut self) {
        let request = self.request.take().expect("one prepared online request");
        let _setter = self.owner.vm.system_flags.lock_selected_setter();
        let mut requests = self
            .owner
            .requests
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        requests.reserved -= 1;
        if requests.active.is_none() {
            let previous = self.owner.activate_count(request.target);
            requests.active = Some(ActiveRequest { request, previous });
        } else {
            requests.queued.push_back(request);
        }
        drop(requests);
        self.owner.doorbells.ring_all();
    }
}

/// The issuing Task retains the same original call until physical completion.
/// An observed previous-count result remains here across result-build refusal.
pub(crate) struct PendingSchedulerOnline {
    pub(crate) call: Option<dreamvm_interp::ResidentProcessBifCall>,
    completion: SchedulerOnlineCompletion,
    previous: Option<usize>,
}

pub(crate) struct PendingSchedulerOnlineFlight {
    call: Option<dreamvm_interp::ResidentProcessBifCallTransfer>,
    completion: SchedulerOnlineCompletion,
    previous: Option<usize>,
}

impl PendingSchedulerOnline {
    pub(crate) fn new(
        call: dreamvm_interp::ResidentProcessBifCall,
        completion: SchedulerOnlineCompletion,
    ) -> Self {
        Self {
            call: Some(call),
            completion,
            previous: None,
        }
    }

    /// Qualify only the completion control for this original stopped call.
    pub(crate) fn matches_completion(&self, identity: &SchedulerOnlineOperationIdentity) -> bool {
        self.completion.identity.same_operation(identity)
    }

    pub(crate) fn previous(&mut self) -> Result<Option<usize>, mpsc::error::TryRecvError> {
        if self.previous.is_none() {
            self.previous = self.completion.poll()?;
        }
        Ok(self.previous)
    }

    pub(crate) fn into_owner_transfer(self) -> PendingSchedulerOnlineFlight {
        PendingSchedulerOnlineFlight {
            call: self
                .call
                .map(dreamvm_interp::ResidentProcessBifCall::into_owner_transfer),
            completion: self.completion,
            previous: self.previous,
        }
    }
}

impl PendingSchedulerOnlineFlight {
    pub(crate) fn restore(self) -> PendingSchedulerOnline {
        PendingSchedulerOnline {
            call: self
                .call
                .map(dreamvm_interp::ResidentProcessBifCallTransfer::restore),
            completion: self.completion,
            previous: self.previous,
        }
    }
}

/// Original complete resident flight on the scheduler-owned movement lane.
/// The source's empty inverse allocations stay with its canonical placeholder.
pub(crate) struct MigrationOffer {
    pub(crate) flight: crate::resident_store::ResidentBodyOwnerTransfer,
    pub(crate) migration: dreamvm_process::PidMigration,
    pub(crate) membership: crate::resident_store::ResidentMigrationMembership,
    pub(crate) origin: crate::resident_store::ResidentMigrationPendingOrigin,
    pub(crate) reply: MigrationReply,
}

/// One preadmitted reply, conserved through target preparation and refusal.
pub(crate) struct MigrationReply {
    pub(crate) sender: Sender<MigrationEnvelope>,
    pub(crate) batch: PreparedOwnedBatch<MigrationEnvelope>,
    pub(crate) wake: Arc<tokio::sync::Notify>,
    pub(crate) doorbell: Arc<SchedulerDoorbell>,
}

pub(crate) enum MigrationEnvelope {
    Offer(MigrationOffer),
    Refused {
        flight: crate::resident_store::ResidentBodyOwnerTransfer,
        migration: dreamvm_process::PidMigration,
    },
    Installed(crate::resident_store::ResidentMigrationDestinationAck),
}

pub(crate) struct MigrationRoute {
    pub(crate) sender: Sender<MigrationEnvelope>,
    pub(crate) wake: Arc<tokio::sync::Notify>,
    pub(crate) doorbell: Arc<SchedulerDoorbell>,
}

/// Source-thread-only rollback custody for the original empty Store seat.
pub(crate) struct SourceMigration {
    pub(crate) seat: Option<crate::resident_store::ResidentMigrationSource>,
    pub(crate) phase: SourceMigrationPhase,
}

#[allow(
    clippy::large_enum_variant,
    reason = "cold migration phases retain original refused custody and preadmitted inverse storage without allocating during rollback"
)]
pub(crate) enum SourceMigrationPhase {
    Awaiting(crate::resident_store::ResidentBodyOwnerRollbackStorage),
    CommitAck {
        ack: crate::resident_store::ResidentMigrationDestinationAck,
        inverse: crate::resident_store::ResidentBodyOwnerRollbackStorage,
    },
    Restore {
        custody: crate::resident_store::ResidentBodyOwnerRefusedCustody,
        inverse: crate::resident_store::ResidentBodyOwnerRollbackStorage,
        proof: SourceReseatProof,
    },
    Reseat {
        body: crate::resident_store::ResidentBodyOwner,
        proof: SourceReseatProof,
    },
    FinishArrival {
        restoration: crate::resident_store::ResidentMigrationArrivalRestoration,
        migration: dreamvm_process::PidMigration,
    },
}

pub(crate) enum SourceReseatProof {
    Unstarted {
        fence: dreamvm_process::ArrivalOwnerTransferFence,
    },
    Moving(dreamvm_process::PidMigration),
}

/// A refused installed heap remains on its actual destination thread until
/// exact undo succeeds. Neither this custody nor a restored body is transport.
pub(crate) enum TargetMigration {
    Offer(MigrationOffer),
    Reply(MigrationReply),
    Undo {
        custody: crate::resident_store::ResidentBodyOwnerRefusedCustody,
        migration: dreamvm_process::PidMigration,
        reply: MigrationReply,
    },
    FinishArrival {
        installation: crate::resident_store::ResidentMigrationArrivalInstallation,
        migration: dreamvm_process::PidMigration,
        reply: MigrationReply,
    },
}

pub(crate) struct MigrationHome {
    pub(crate) home: usize,
    pub(crate) receiver: dreamvm_resources::cross_sched::Receiver<MigrationEnvelope>,
    pub(crate) routes: Arc<[MigrationRoute]>,
    pub(crate) source: Option<SourceMigration>,
    // Original PID transport only; Process.scheduler_binding stays authoritative.
    pub(crate) binding_nominations: VecDeque<dreamvm_term::Pid>,
    pub(crate) target: Option<TargetMigration>,
}

impl MigrationHome {
    pub(crate) fn has_pending_custody(&self) -> bool {
        self.source.is_some()
            || self.target.is_some()
            || !self.receiver.is_empty()
            || !self.binding_nominations.is_empty()
    }

    /// Give each physical owner its sole movement consumer. The shared routes
    /// carry only the original complete flight and its exact response.
    pub(crate) fn topology(
        wakes: &[Arc<tokio::sync::Notify>],
        doorbells: &[Arc<SchedulerDoorbell>],
    ) -> Vec<Self> {
        assert_eq!(wakes.len(), doorbells.len());
        let (routes, receivers): (Vec<_>, Vec<_>) = wakes
            .iter()
            .zip(doorbells)
            .map(|(wake, doorbell)| {
                let (sender, receiver) =
                    dreamvm_resources::cross_sched::Channel::<MigrationEnvelope>::new();
                (
                    MigrationRoute {
                        sender,
                        wake: Arc::clone(wake),
                        doorbell: Arc::clone(doorbell),
                    },
                    receiver,
                )
            })
            .unzip();
        let routes: Arc<[MigrationRoute]> = routes.into();
        receivers
            .into_iter()
            .enumerate()
            .map(|(home, receiver)| Self {
                home,
                receiver,
                routes: Arc::clone(&routes),
                source: None,
                binding_nominations: VecDeque::new(),
                target: None,
            })
            .collect()
    }

    pub(crate) fn prepare_reply(&self) -> Result<MigrationReply, ()> {
        let route = self.routes.get(self.home).ok_or(())?;
        Ok(MigrationReply {
            sender: route.sender.clone(),
            batch: PreparedOwnedBatch::try_with_capacity(1).map_err(|_| ())?,
            wake: Arc::clone(&route.wake),
            doorbell: Arc::clone(&route.doorbell),
        })
    }
}

impl MigrationReply {
    /// A target writes exactly one result into the source's original reply seat.
    /// Queue refusal retains that same completed result for the target retry.
    pub(crate) fn complete(
        mut self,
        result: MigrationEnvelope,
        activity: Option<&dreamvm_resources::CrossSchedulerActivity>,
        home: usize,
    ) -> Result<(), Self> {
        self.batch.push_prepared(result);
        self.retry(activity, home)
    }

    pub(crate) fn retry(
        mut self,
        activity: Option<&dreamvm_resources::CrossSchedulerActivity>,
        home: usize,
    ) -> Result<(), Self> {
        if let Some(activity) = activity {
            activity.record(home);
        }
        match self.sender.commit_prepared(self.batch) {
            Ok(()) => {
                self.doorbell.ring();
                self.wake.notify_one();
                Ok(())
            }
            Err(batch) => {
                self.batch = batch;
                Err(self)
            }
        }
    }
}
