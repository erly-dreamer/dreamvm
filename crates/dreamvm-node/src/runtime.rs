//! Runtime ownership for one distributed node's network lifecycle.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, TryLockError, Weak, mpsc};
use std::time::Duration;

use dreamvm_host_runtime::SchedulerRuntimeService;
use dreamvm_node_substrate::ReplyScope;
use dreamvm_process::PendingDistLinkExitDrain;
use dreamvm_sched::{Scheduler, SchedulerId};

use crate::driver::WorkerDistOp;
use crate::listener::AccountedNodeFuture;
use crate::{DreamNode, EpmdLease, EpmdOwnership, InboundListenerEvent, InboundListenerTask};

const WORKER_DIST_OPS_PER_DRIVE: usize = 64;
const DYNAMIC_WORKER_QUEUE_CAPACITY: usize = 64;

/// Owns the network-side lifecycle of one distributed DREAM node.
///
/// The scheduler remains externally owned: a runtime integration must call
/// [`DreamNode::drive_scheduler_once`] between scheduler batches. This type
/// owns the pieces which must otherwise be kept in lockstep around that drive
/// loop: node identity and peers, the off-scheduler inbound listener task, and
/// the optional EPMD lease.
///
/// Graceful shutdown is deliberately split in two. Call
/// [`begin_shutdown`](Self::begin_shutdown) before draining the scheduler, then
/// call [`finish_shutdown`](Self::finish_shutdown) after the drain. This stops
/// new inbound connections without clearing the identity existing peers need
/// during the drain, then closes peers and EPMD in dependency order.
#[must_use = "a distribution runtime must remain alive while its node is serving"]
pub struct DistributionRuntime {
    node: DreamNode,
    listener: InboundListenerTask,
    epmd: Option<EpmdLease>,
    accepting: bool,
    control: Option<tokio::sync::mpsc::UnboundedReceiver<DistributionControlRequest>>,
    worker_ops_tx: mpsc::Sender<WorkerDistOp>,
    worker_ops_rx: mpsc::Receiver<WorkerDistOp>,
    pending_link_exits: Option<PendingDistLinkExitDrain>,
    dynamic_workers: Option<DynamicWorkerBinding>,
    coordinator_notify: Option<Arc<tokio::sync::Notify>>,
    worker_node_name: Option<erly_symbols::NodeName>,
    configured_kernel: Option<(
        dreamvm_term::Pid,
        dreamvm_resources::net_kernel_lifecycle::NetKernelHostLifecycle,
    )>,
}

pub(crate) struct DistributionWorkerRuntime {
    ops: mpsc::Sender<WorkerDistOp>,
    context: Option<dreamvm_alloc::AccountingContext>,
    coordinator_notify: Option<Arc<tokio::sync::Notify>>,
    node_name: Option<erly_symbols::NodeName>,
    identity_installed: bool,
}

pub(crate) struct DynamicDistributionWorkerRuntime {
    pub(crate) coordinator: DistributionWorkerSender,
    pub(crate) coordinator_notify: Arc<tokio::sync::Notify>,
    pub(crate) node_name: erly_symbols::NodeName,
    pub(crate) identity_installed: bool,
    pub(crate) retained: Option<WorkerDistOp>,
}

struct DynamicWorkerBinding {
    vm_scope: ReplyScope,
    primary_scheduler: SchedulerId,
    coordinator: DistributionWorkerCoordinatorLease,
}

struct DistributionWorkerCoordinator {
    queued: Mutex<VecDeque<WorkerDistOp>>,
    queued_count: AtomicUsize,
    #[cfg(test)]
    high_water: AtomicUsize,
}

#[derive(Clone)]
pub(crate) struct DistributionWorkerCoordinatorLease(Arc<DistributionWorkerCoordinator>);

#[derive(Clone)]
pub(crate) struct DistributionWorkerSender(Weak<DistributionWorkerCoordinator>);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DistributionWorkerCoordinatorStopped;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DynamicWorkerAccessError {
    Unbound,
    ForeignRuntime,
}

/// Why a distribution runtime could not bind its optional dynamic worker lane.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum DistributionWorkerRuntimeBindError {
    /// The node coordinator and scheduler do not share the same atom table.
    #[error("distribution runtime and scheduler do not share one atom table")]
    ForeignAtomTable,
    /// This runtime was already bound to a different scheduler-set primary.
    #[error("distribution runtime is already bound to another scheduler-set primary")]
    AlreadyBound,
}

/// Why the post-quiescence dynamic worker drain rejected its scheduler.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum DistributionWorkerDrainError {
    /// Dynamic workers were never bound to a scheduler-set primary.
    #[error("distribution runtime has no dynamic worker binding")]
    UnboundRuntime,
    /// The supplied scheduler is not the primary recorded by the binding.
    #[error("distribution worker drain requires its bound scheduler-set primary")]
    ForeignPrimary,
}

impl DistributionWorkerCoordinatorLease {
    pub(crate) fn new() -> Self {
        Self(Arc::new(DistributionWorkerCoordinator {
            queued: Mutex::new(VecDeque::with_capacity(DYNAMIC_WORKER_QUEUE_CAPACITY)),
            queued_count: AtomicUsize::new(0),
            #[cfg(test)]
            high_water: AtomicUsize::new(0),
        }))
    }

    pub(crate) fn sender(&self) -> DistributionWorkerSender {
        DistributionWorkerSender(Arc::downgrade(&self.0))
    }

    fn try_recv(&self) -> Result<WorkerDistOp, mpsc::TryRecvError> {
        let mut queued = match self.0.queued.try_lock() {
            Ok(queued) => queued,
            Err(TryLockError::WouldBlock) => return Err(mpsc::TryRecvError::Empty),
            Err(TryLockError::Poisoned(_)) => {
                panic!("distribution worker queue poisoned")
            }
        };
        let Some(op) = queued.pop_front() else {
            return Err(mpsc::TryRecvError::Empty);
        };
        self.0.queued_count.fetch_sub(1, Ordering::Release);
        Ok(op)
    }

    fn take_spawn_requests(&self) -> Option<Vec<dreamvm_process::PendingDistSpawnRequest>> {
        let mut queued = self
            .0
            .queued
            .lock()
            .expect("distribution worker queue poisoned");
        let position = queued
            .iter()
            .position(|op| matches!(op, WorkerDistOp::SpawnRequests(_)))?;
        let Some(WorkerDistOp::SpawnRequests(requests)) = queued.remove(position) else {
            unreachable!("selected worker operation is a spawn batch");
        };
        self.0.queued_count.fetch_sub(1, Ordering::Release);
        Some(requests)
    }

    fn queued_count(&self) -> usize {
        self.0.queued_count.load(Ordering::Acquire)
    }

    #[cfg(test)]
    fn high_water(&self) -> usize {
        self.0.high_water.load(Ordering::Acquire)
    }
}

impl DistributionWorkerSender {
    fn coordinator(
        &self,
    ) -> Result<Arc<DistributionWorkerCoordinator>, DistributionWorkerCoordinatorStopped> {
        self.0.upgrade().ok_or(DistributionWorkerCoordinatorStopped)
    }
}

impl DistributionWorkerCoordinator {
    // Queue refusal returns the original owned operation for restoration.
    // Boxing that refusal would add allocation after its batch was withdrawn.
    #[allow(clippy::result_large_err)]
    fn try_send(&self, op: WorkerDistOp) -> Result<(), WorkerDistOp> {
        let mut queued = match self.queued.try_lock() {
            Ok(queued) => queued,
            Err(TryLockError::WouldBlock) => return Err(op),
            Err(TryLockError::Poisoned(_)) => {
                panic!("distribution worker queue poisoned")
            }
        };
        if queued.len() == DYNAMIC_WORKER_QUEUE_CAPACITY {
            return Err(op);
        }
        queued.push_back(op);
        #[cfg(not(test))]
        self.queued_count.fetch_add(1, Ordering::Release);
        #[cfg(test)]
        {
            let count = self.queued_count.fetch_add(1, Ordering::Release) + 1;
            self.high_water.fetch_max(count, Ordering::Relaxed);
        }
        Ok(())
    }
}

enum DistributionControlRequest {
    Connect {
        peer: erly_symbols::NodeName,
        timeout: Duration,
        reply: std::sync::mpsc::SyncSender<Result<(), DistributionControlError>>,
    },
    Disconnect {
        peer: erly_symbols::NodeName,
        reply: std::sync::mpsc::SyncSender<Result<(), DistributionControlError>>,
    },
    ConnectedNodes {
        reply: std::sync::mpsc::SyncSender<Vec<erly_symbols::NodeName>>,
    },
    /// Install (`Some`) or clear (`None`) an inbound message fault for frames
    /// arriving from `from`.
    SetLinkFault {
        from: erly_symbols::NodeName,
        mode: Option<crate::link_fault::LinkFaultMode>,
        reply: std::sync::mpsc::SyncSender<()>,
    },
}

#[derive(Clone)]
pub(crate) struct DistributionControl {
    sender: tokio::sync::mpsc::UnboundedSender<DistributionControlRequest>,
}

pub(crate) enum DistributionControlError {
    Node(crate::NodeCoordError),
    Timeout,
    Stopped,
}

impl DistributionControl {
    pub(crate) fn connect(
        &self,
        peer: &erly_symbols::NodeName,
        timeout: Duration,
    ) -> Result<(), DistributionControlError> {
        let (reply, result) = std::sync::mpsc::sync_channel(1);
        self.sender
            .send(DistributionControlRequest::Connect {
                peer: peer.clone(),
                timeout,
                reply,
            })
            .map_err(|_| DistributionControlError::Stopped)?;
        result
            .recv_timeout(timeout + Duration::from_secs(1))
            .map_err(|error| match error {
                std::sync::mpsc::RecvTimeoutError::Timeout => DistributionControlError::Timeout,
                std::sync::mpsc::RecvTimeoutError::Disconnected => {
                    DistributionControlError::Stopped
                }
            })?
    }

    /// Install (`Some`) or clear (`None`) an inbound message fault on this node
    /// for frames arriving from `from`.
    pub(crate) fn set_link_fault(
        &self,
        from: erly_symbols::NodeName,
        mode: Option<crate::link_fault::LinkFaultMode>,
        timeout: Duration,
    ) -> Result<(), DistributionControlError> {
        let (reply, result) = std::sync::mpsc::sync_channel(1);
        self.sender
            .send(DistributionControlRequest::SetLinkFault { from, mode, reply })
            .map_err(|_| DistributionControlError::Stopped)?;
        result.recv_timeout(timeout).map_err(|error| match error {
            std::sync::mpsc::RecvTimeoutError::Timeout => DistributionControlError::Timeout,
            std::sync::mpsc::RecvTimeoutError::Disconnected => DistributionControlError::Stopped,
        })
    }

    pub(crate) fn connected_nodes(
        &self,
        timeout: Duration,
    ) -> Result<Vec<erly_symbols::NodeName>, DistributionControlError> {
        let (reply, result) = std::sync::mpsc::sync_channel(1);
        self.sender
            .send(DistributionControlRequest::ConnectedNodes { reply })
            .map_err(|_| DistributionControlError::Stopped)?;
        result.recv_timeout(timeout).map_err(|error| match error {
            std::sync::mpsc::RecvTimeoutError::Timeout => DistributionControlError::Timeout,
            std::sync::mpsc::RecvTimeoutError::Disconnected => DistributionControlError::Stopped,
        })
    }

    pub(crate) fn disconnect(
        &self,
        peer: &erly_symbols::NodeName,
        timeout: Duration,
    ) -> Result<(), DistributionControlError> {
        let (reply, result) = std::sync::mpsc::sync_channel(1);
        self.sender
            .send(DistributionControlRequest::Disconnect {
                peer: peer.clone(),
                reply,
            })
            .map_err(|_| DistributionControlError::Stopped)?;
        result.recv_timeout(timeout).map_err(|error| match error {
            std::sync::mpsc::RecvTimeoutError::Timeout => DistributionControlError::Timeout,
            std::sync::mpsc::RecvTimeoutError::Disconnected => DistributionControlError::Stopped,
        })?
    }
}

impl DistributionRuntime {
    /// Compose an already configured node with its EPMD ownership.
    ///
    /// `epmd` is `None` for fixed-port operation which bypasses EPMD. When a
    /// lease is supplied, the caller must have configured `node` to use the
    /// lease's [`EpmdLease::address`]. The node may already be listening; this
    /// constructor performs no I/O and starts no task.
    pub fn new(node: DreamNode, epmd: Option<EpmdLease>) -> Self {
        let context = node.allocation_context().cloned();
        let _scope = context
            .as_ref()
            .map(dreamvm_alloc::AccountingContext::enter);
        let (worker_ops_tx, worker_ops_rx) = mpsc::channel();
        Self {
            node,
            listener: InboundListenerTask::new(),
            epmd,
            accepting: true,
            control: None,
            worker_ops_tx,
            worker_ops_rx,
            pending_link_exits: None,
            dynamic_workers: None,
            coordinator_notify: None,
            worker_node_name: None,
            configured_kernel: None,
        }
    }

    /// Settle the original supervised child's claim on configured transport.
    ///
    /// The launcher has already bound this node before the boot supervisor
    /// starts. This consumes its native child's original request without
    /// creating another listener or process. Call between scheduler slots,
    /// including while the original supervisor is shutting down.
    #[doc(hidden)]
    pub async fn service_configured_net_kernel(&mut self, scheduler: &mut Scheduler) {
        use dreamvm_bif_erlang::lifecycle::{
            drain_net_kernel_start_requests, drain_net_kernel_stop_requests,
        };
        use dreamvm_bif_erlang::{NetKernelStartError, NetKernelStopError};

        for request in drain_net_kernel_start_requests(&scheduler.net_kernel_start_queue()) {
            let local = self.node.local_name().as_str();
            let name_matches = request.name == local
                || (!request.name.contains('@')
                    && local
                        .split_once('@')
                        .is_some_and(|(name, _)| name == request.name));
            let current = dreamvm_node_substrate::ResidentHostEffects::try_bind_current(
                scheduler.host_op_sender(),
                request.child.clone(),
            )
            .is_ok_and(|effects| effects.generation() == request.generation);
            let domain_matches = scheduler
                .init_args()
                .node_name_mode()
                .is_some_and(|mode| mode.is_long() == request.opts.longnames);
            let result = if !self.accepting
                || !current
                || request.lifecycle.is_stopping()
                || !name_matches
                || !domain_matches
                || request.registrar.as_str() != self.node.effective_epmd_module()
            {
                Err(NetKernelStartError::Failure("nodistribution".to_owned()))
            } else if let Some((pid, _)) = &self.configured_kernel {
                Err(NetKernelStartError::AlreadyStarted(pid.clone()))
            } else if let Err(error) = self.node.apply_kernel_tick_configuration(
                Duration::from_millis(request.opts.net_ticktime_ms),
                request.opts.net_tickintensity,
            ) {
                Err(NetKernelStartError::Failure(error.to_string()))
            } else {
                scheduler
                    .net_ticktime_state()
                    .publish_stable(request.opts.net_ticktime_ms);
                dreamvm_bif_erlang::lifecycle::apply_net_kernel_start_node_flags(
                    &scheduler.vm_registries(),
                    &request.opts,
                );
                self.configured_kernel = Some((request.child.clone(), request.lifecycle));
                Ok(request.child)
            };
            let _ = request.reply.send(result);
        }

        for request in drain_net_kernel_stop_requests(&scheduler.net_kernel_stop_queue()) {
            if let Some((_, lifecycle)) = self.configured_kernel.take() {
                // The original child has relinquished its producer segment
                // before requesting stop. Fence its remaining producers, then
                // retire transport before allowing its terminal reply.
                lifecycle.stop().await;
                self.finish_transport().await;
                let _ = request.reply.send(Ok(()));
            } else {
                let _ = request.reply.send(Err(NetKernelStopError::NotFound));
            }
        }
    }

    /// Bind the wake signal for the scheduler which owns this coordinator.
    ///
    /// Named embedded composition installs this before worker services are
    /// created. The signal avoids waiting for the scheduler's idle backstop
    /// when a sibling publishes outbound distribution work.
    pub(crate) fn set_coordinator_notify(&mut self, notify: Arc<tokio::sync::Notify>) {
        self.coordinator_notify = Some(notify);
    }

    /// Publish the static node identity which sibling resident owners inherit
    /// when their service instances begin driving.
    pub(crate) fn set_worker_node_name(&mut self, node: erly_symbols::NodeName) {
        self.worker_node_name = Some(node);
    }

    /// Bind the optional dynamic-worker lane to one scheduler-set primary.
    ///
    /// This is separate from [`Self::new`] so ordinary statically named nodes
    /// retain their direct worker channel and pay no dynamic-lane locking or
    /// weak-capability cost. Repeating the same binding is harmless; rebinding
    /// to another primary fails closed.
    #[doc(hidden)]
    pub fn bind_dynamic_workers(
        &mut self,
        primary: &Scheduler,
    ) -> Result<(), DistributionWorkerRuntimeBindError> {
        if !self.node.shares_atom_table(&primary.arc_atom_table()) {
            return Err(DistributionWorkerRuntimeBindError::ForeignAtomTable);
        }
        let vm_scope = primary.dynamic_distribution_vm_scope();
        let primary_scheduler = primary.scheduler_id();
        if let Some(binding) = &self.dynamic_workers {
            return if binding.primary_scheduler == primary_scheduler
                && binding.vm_scope.same_vm(&vm_scope)
            {
                Ok(())
            } else {
                Err(DistributionWorkerRuntimeBindError::AlreadyBound)
            };
        }
        self.dynamic_workers = Some(DynamicWorkerBinding {
            vm_scope,
            primary_scheduler,
            coordinator: DistributionWorkerCoordinatorLease::new(),
        });
        Ok(())
    }

    pub(crate) fn dynamic_worker_runtime(
        &self,
        expected_scope: &ReplyScope,
        expected_primary: SchedulerId,
        coordinator_notify: Arc<tokio::sync::Notify>,
    ) -> Result<
        (
            DistributionWorkerCoordinatorLease,
            DynamicDistributionWorkerRuntime,
        ),
        DynamicWorkerAccessError,
    > {
        let binding = self
            .dynamic_workers
            .as_ref()
            .ok_or(DynamicWorkerAccessError::Unbound)?;
        if binding.primary_scheduler != expected_primary
            || !binding.vm_scope.same_vm(expected_scope)
        {
            return Err(DynamicWorkerAccessError::ForeignRuntime);
        }
        Ok((
            binding.coordinator.clone(),
            DynamicDistributionWorkerRuntime {
                coordinator: binding.coordinator.sender(),
                coordinator_notify,
                node_name: self.node.local_name().clone(),
                identity_installed: false,
                retained: None,
            },
        ))
    }

    /// Drive one bounded batch published by active dynamic workers.
    ///
    /// The dynamic owner calls this immediately before the primary node drive.
    /// Shared auto-connect requests are resolved first so a worker operation
    /// published in the same cycle observes the new connection. This active
    /// path is deliberately distinct from [`Self::drain_quiesced_worker_ops`],
    /// which consumes every final operation only after worker acknowledgements.
    #[doc(hidden)]
    pub async fn drive_dynamic_worker_ops(
        &mut self,
        primary: &mut Scheduler,
    ) -> Result<usize, DistributionWorkerDrainError> {
        let binding = self
            .dynamic_workers
            .as_ref()
            .ok_or(DistributionWorkerDrainError::UnboundRuntime)?;
        let vm_scope = primary.dynamic_distribution_vm_scope();
        if binding.primary_scheduler != primary.scheduler_id()
            || !binding.vm_scope.same_vm(&vm_scope)
        {
            return Err(DistributionWorkerDrainError::ForeignPrimary);
        }
        let coordinator = binding.coordinator.clone();
        if matches!(
            primary.arc_environment().halt_cell.get(),
            Some((_, dreamvm_sched::HaltKind::Immediate))
        ) {
            return Ok(self.retire_terminal_dynamic_worker_ops(
                primary,
                &coordinator,
                WORKER_DIST_OPS_PER_DRIVE,
            ));
        }
        crate::driver::drain_beam_connect_requests(&mut self.node, primary).await;
        if coordinator.queued_count() == 0 {
            return Ok(0);
        }
        Ok(self
            .flush_dynamic_worker_ops(primary, &coordinator, WORKER_DIST_OPS_PER_DRIVE)
            .await)
    }

    /// Drain every operation published before worker-quiescence acknowledgements.
    ///
    /// The dynamic worker bridge orders each endpoint's final publication before
    /// its acknowledgement. Its owner calls this only after all acknowledgements
    /// arrive and before releasing peers or the registered identity. The return
    /// value is the number of worker batches applied by this drain.
    #[doc(hidden)]
    pub async fn drain_quiesced_worker_ops(
        &mut self,
        primary: &mut Scheduler,
    ) -> Result<usize, DistributionWorkerDrainError> {
        let binding = self
            .dynamic_workers
            .as_ref()
            .ok_or(DistributionWorkerDrainError::UnboundRuntime)?;
        let vm_scope = primary.dynamic_distribution_vm_scope();
        if binding.primary_scheduler != primary.scheduler_id()
            || !binding.vm_scope.same_vm(&vm_scope)
        {
            return Err(DistributionWorkerDrainError::ForeignPrimary);
        }
        let coordinator = binding.coordinator.clone();
        Ok(self
            .flush_dynamic_worker_ops(primary, &coordinator, usize::MAX)
            .await)
    }

    /// Fail unpublished spawns after all dynamic workers acknowledge quiescence.
    ///
    /// This consumes only the finite original spawn cohort. Other worker output
    /// keeps its FIFO position, and installed frames retain node-down ownership.
    /// No scheduler slot, requester query, or wire frame advances here.
    ///
    /// # Errors
    ///
    /// Returns an error if a bound runtime receives a different primary or VM.
    #[doc(hidden)]
    pub fn fail_unpublished_dist_spawns(
        &mut self,
        primary: &mut Scheduler,
    ) -> Result<(), DistributionWorkerDrainError> {
        let coordinator = if let Some(binding) = &self.dynamic_workers {
            if binding.primary_scheduler != primary.scheduler_id()
                || !binding
                    .vm_scope
                    .same_vm(&primary.dynamic_distribution_vm_scope())
            {
                return Err(DistributionWorkerDrainError::ForeignPrimary);
            }
            Some(binding.coordinator.clone())
        } else {
            None
        };
        self.node.fail_unpublished_dist_spawns(primary);
        let requests = primary.dist_outbox().take_spawn_requests();
        self.node
            .fail_unpublished_dist_spawn_requests(requests, primary);
        if let Some(coordinator) = coordinator {
            while let Some(requests) = coordinator.take_spawn_requests() {
                // Extraction releases the original queue lock before publication
                // or retirement of any owned request graph.
                self.node
                    .fail_unpublished_dist_spawn_requests(requests, primary);
            }
        }
        Ok(())
    }

    /// Whether final worker teardown still retains its original FIFO or head.
    ///
    /// # Errors
    ///
    /// Returns an error unless `primary` is this runtime's exact bound primary.
    #[doc(hidden)]
    pub fn quiesced_worker_ops_pending(
        &self,
        primary: &Scheduler,
    ) -> Result<bool, DistributionWorkerDrainError> {
        let binding = self
            .dynamic_workers
            .as_ref()
            .ok_or(DistributionWorkerDrainError::UnboundRuntime)?;
        if binding.primary_scheduler != primary.scheduler_id()
            || !binding
                .vm_scope
                .same_vm(&primary.dynamic_distribution_vm_scope())
        {
            return Err(DistributionWorkerDrainError::ForeignPrimary);
        }
        Ok(binding.coordinator.queued_count() != 0
            || self.node.selected_dist_outbound_pending()
            || self.pending_link_exits.is_some())
    }

    #[cfg(test)]
    pub(crate) fn try_take_worker_op_for_test(&self) -> Option<WorkerDistOp> {
        self.dynamic_workers
            .as_ref()
            .and_then(|binding| binding.coordinator.try_recv().ok())
    }

    #[cfg(test)]
    // Preserve the original move-only operation on refusal, as the production
    // sender does, without allocating after withdrawal.
    #[allow(clippy::result_large_err)]
    pub(crate) fn try_enqueue_worker_op_for_test(
        &self,
        op: WorkerDistOp,
    ) -> Result<(), WorkerDistOp> {
        let binding = self
            .dynamic_workers
            .as_ref()
            .expect("test runtime must bind dynamic workers first");
        binding.coordinator.0.try_send(op)
    }

    #[cfg(test)]
    pub(crate) fn dynamic_worker_queue_high_water_for_test(&self) -> usize {
        self.dynamic_workers
            .as_ref()
            .map_or(0, |binding| binding.coordinator.high_water())
    }

    pub(crate) fn enable_control(&mut self) -> DistributionControl {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        self.control = Some(receiver);
        DistributionControl { sender }
    }

    /// Borrow the distribution coordinator.
    pub fn node(&self) -> &DreamNode {
        &self.node
    }

    /// Mutably borrow the distribution coordinator for scheduler driving,
    /// dialing, and runtime-specific configuration.
    pub fn node_mut(&mut self) -> &mut DreamNode {
        &mut self.node
    }

    /// Whether this runtime owns or borrows its EPMD service.
    pub fn epmd_ownership(&self) -> Option<EpmdOwnership> {
        self.epmd.as_ref().map(EpmdLease::ownership)
    }

    /// Whether an inbound handshake task is active.
    pub fn listener_is_running(&self) -> bool {
        self.listener.is_running()
    }

    /// Wait until the active inbound handshake finishes.
    ///
    /// This is cancellation-safe and returns `false` when no task is active.
    pub async fn wait_listener_ready(&mut self) -> bool {
        self.listener.wait_ready().await
    }

    /// Settle a completed handshake and keep one accept task in flight.
    ///
    /// Call this outside a `select!` after a listener wake, and once per normal
    /// drive-loop iteration. It never waits for an active handshake: only an
    /// already completed task is joined and folded into the peer pool.
    pub async fn service_listener(&mut self) -> Option<InboundListenerEvent> {
        if !self.accepting {
            return None;
        }
        if self.listener.is_ready() {
            let _ = self.listener.wait_ready().await;
        }
        let event = self.listener.settle_ready(&mut self.node).await;
        self.listener.start(&mut self.node);
        event
    }

    /// Stop accepting before the scheduler's graceful drain.
    ///
    /// A pending accept is cancelled and joined. Existing peers and the cached
    /// registered identity remain available until
    /// [`finish_shutdown`](Self::finish_shutdown). Repeated calls are harmless.
    pub async fn begin_shutdown(&mut self) {
        let context = self.node.allocation_context().cloned();
        AccountedNodeFuture::new(self.begin_shutdown_inner(), context).await;
    }

    async fn begin_shutdown_inner(&mut self) {
        self.accepting = false;
        self.listener.shutdown(&mut self.node).await;
    }

    /// Abort the listener task for a hard-exit path.
    ///
    /// This does not wait for task teardown. [`finish_shutdown`](Self::finish_shutdown)
    /// still closes peers and releases EPMD when the surrounding runtime can do
    /// so.
    pub fn abort_listener(&mut self) {
        self.accepting = false;
        self.listener.abort();
    }

    /// Finish teardown after the scheduler drain.
    ///
    /// If [`begin_shutdown`](Self::begin_shutdown) was not called, this method
    /// performs that phase first. It then clears the node's registered identity,
    /// disconnects every peer, resets the VM domain to non-distributed, and
    /// finally stops an owned EPMD task. Consuming the runtime prevents later
    /// work from accidentally restarting its listener.
    pub async fn finish_shutdown(self) {
        let context = self.node.allocation_context().cloned();
        AccountedNodeFuture::new(self.finish_shutdown_inner(), context).await;
    }

    async fn finish_shutdown_inner(mut self) {
        self.finish_transport().await;
    }

    async fn finish_transport(&mut self) {
        self.begin_shutdown().await;
        self.node.stop_listening();
        for peer in self.node.nodes_connected() {
            self.node.disconnect(&peer).await;
        }
        self.node.finish_distribution_stop();
        if let Some(epmd) = self.epmd.take() {
            epmd.shutdown().await;
        }
    }
}

impl SchedulerRuntimeService for DistributionRuntime {
    fn worker_service(&mut self) -> Option<Box<dyn SchedulerRuntimeService>> {
        let context = self.node.allocation_context().cloned();
        let _scope = context
            .as_ref()
            .map(dreamvm_alloc::AccountingContext::enter);
        Some(Box::new(DistributionWorkerRuntime {
            ops: self.worker_ops_tx.clone(),
            context,
            coordinator_notify: self.coordinator_notify.clone(),
            node_name: self.worker_node_name.clone(),
            identity_installed: false,
        }))
    }

    fn drive(&mut self, scheduler: &mut Scheduler, runtime: &tokio::runtime::Handle) {
        let context = self.node.allocation_context().cloned();
        runtime.block_on(AccountedNodeFuture::new(
            async {
                if matches!(
                    scheduler.arc_environment().halt_cell.get(),
                    Some((_, dreamvm_sched::HaltKind::Immediate))
                ) {
                    self.flush_worker_ops(scheduler, WORKER_DIST_OPS_PER_DRIVE)
                        .await;
                    return;
                }
                trace_listener_event(self.service_listener().await);
                crate::driver::quarantine_dist_spawn_cleanup_overflows(&mut self.node, scheduler);
                let peer_queries = self.drive_control(scheduler).await;
                // A worker can publish an operation immediately after its BIF
                // queues the shared auto-connect request. Resolve those requests
                // before touching the worker FIFO so the operation sees the new
                // connection rather than producing a premature `noconnection`.
                // `drive_scheduler_once` repeats this drain as the ordinary
                // scheduler-facing backstop.
                crate::driver::drain_beam_connect_requests(&mut self.node, scheduler).await;
                self.flush_worker_ops(scheduler, WORKER_DIST_OPS_PER_DRIVE)
                    .await;
                if let Err(error) = self.node.drive_scheduler_once(scheduler).await {
                    tracing::debug!(%error, "embedded distribution drive failed");
                }
                trace_listener_event(self.service_listener().await);
                for reply in peer_queries {
                    let _ = reply.send(self.node.nodes_connected());
                }
            },
            context,
        ));
    }

    fn begin_shutdown(&mut self, _scheduler: &mut Scheduler, runtime: &tokio::runtime::Handle) {
        runtime.block_on(DistributionRuntime::begin_shutdown(self));
    }

    fn finish_shutdown(
        self: Box<Self>,
        scheduler: &mut Scheduler,
        runtime: &tokio::runtime::Handle,
    ) {
        let mut distribution = *self;
        let context = distribution.node.allocation_context().cloned();
        runtime.block_on(AccountedNodeFuture::new(
            async {
                // Worker services have finished before the primary service reaches
                // this point. Flush their final detached batches while the peer
                // pool and registered node identity are still alive.
                loop {
                    let drained = distribution.flush_worker_ops(scheduler, usize::MAX).await;
                    let final_halt = matches!(
                        scheduler.arc_environment().halt_cell.get(),
                        Some((_, dreamvm_sched::HaltKind::Immediate))
                    );
                    if !final_halt
                        || (drained == 0
                            && !distribution.node.selected_dist_outbound_pending()
                            && distribution.pending_link_exits.is_none())
                    {
                        break;
                    }
                    // The final halt leaves original control/fence consumers live.
                    match scheduler.run_one() {
                        dreamvm_sched::RunResult::ProcessCapacityWait(wait) => {
                            scheduler.park_for_process_capacity(wait)
                        }
                        dreamvm_sched::RunResult::ResidentActionWait(_)
                        | dreamvm_sched::RunResult::ProfileDeliveryWait
                        | dreamvm_sched::RunResult::TraceLifecycleWait => {
                            scheduler.park_for_io_public(10)
                        }
                        _ => std::thread::yield_now(),
                    }
                }
                distribution.finish_shutdown().await;
            },
            context,
        ));
    }

    fn abort(self: Box<Self>, _scheduler: &mut Scheduler, runtime: &tokio::runtime::Handle) {
        let mut distribution = *self;
        distribution.abort_listener();
        runtime.block_on(distribution.finish_shutdown());
    }
}

impl DistributionRuntime {
    async fn flush_worker_ops(&mut self, scheduler: &mut Scheduler, limit: usize) -> usize {
        if limit == 0 {
            return 0;
        }
        if matches!(
            scheduler.arc_environment().halt_cell.get(),
            Some((_, dreamvm_sched::HaltKind::Immediate))
        ) {
            if !self.node.retire_selected_dist_terminal(scheduler) {
                return 0;
            }
            if let Some(batch) = self.pending_link_exits.take() {
                crate::driver::retire_terminal_link_exits(batch);
            }
            let mut drained = 0;
            while drained < limit {
                let Ok(op) = self.worker_ops_rx.try_recv() else {
                    break;
                };
                drained += 1;
                crate::driver::retire_terminal_worker_op(&mut self.node, op);
                if !self.node.retire_selected_dist_terminal(scheduler) {
                    return drained;
                }
            }
            if drained < limit {
                crate::driver::retire_terminal_primary_outbox(&mut self.node, scheduler);
            }
            return drained;
        }

        if self.node.selected_dist_outbound_pending() {
            return 0;
        }
        let mut drained = 0;
        if let Some(pending) = self.pending_link_exits.take() {
            let inbox = scheduler.dist_inbox_sender();
            if let Some(pending) =
                crate::driver::flush_dist_link_exits(&mut self.node, pending, &inbox).await
            {
                self.pending_link_exits = Some(pending);
                return drained;
            }
            drained += 1;
        }
        while drained < limit {
            let Ok(op) = self.worker_ops_rx.try_recv() else {
                break;
            };
            drained += 1;
            match op {
                WorkerDistOp::Links(batch) => {
                    crate::driver::flush_dist_links(&mut self.node, batch, scheduler).await;
                }
                WorkerDistOp::Monitors(batch) => {
                    crate::driver::flush_dist_monitors(&mut self.node, batch, scheduler).await;
                }
                WorkerDistOp::Sends(batch) => {
                    crate::driver::flush_dist_sends(&mut self.node, batch).await;

                    return drained;
                }
                WorkerDistOp::Demonitors(batch) => {
                    let inbox = scheduler.dist_inbox_sender();
                    crate::driver::flush_dist_demonitors(&mut self.node, batch, &inbox).await;
                }

                WorkerDistOp::GroupLeaders(batch) => {
                    crate::driver::flush_dist_group_leaders(&mut self.node, batch, scheduler).await;
                    return drained;
                }
                WorkerDistOp::Exits(batch) => {
                    let inbox = scheduler.dist_inbox_sender();
                    crate::driver::flush_dist_exits(&mut self.node, batch, &inbox).await;
                }
                WorkerDistOp::SpawnRequests(batch) => {
                    crate::driver::flush_dist_spawn_requests(&mut self.node, batch, scheduler)
                        .await;

                    return drained;
                }
                WorkerDistOp::SpawnReplies(batch) => {
                    crate::driver::flush_dist_spawn_replies(&mut self.node, batch).await;

                    return drained;
                }
                WorkerDistOp::SpawnLinks(batch) => {
                    crate::driver::flush_dist_spawn_links(&mut self.node, batch, scheduler).await;
                }
                WorkerDistOp::SpawnMonitors(batch) => {
                    crate::driver::flush_dist_spawn_monitors(&mut self.node, batch, scheduler)
                        .await;
                }
                WorkerDistOp::LinkExits(batch) => {
                    let inbox = scheduler.dist_inbox_sender();
                    if let Some(batch) =
                        crate::driver::flush_dist_link_exits(&mut self.node, batch, &inbox).await
                    {
                        self.pending_link_exits = Some(batch);
                        return drained;
                    }
                }
                WorkerDistOp::RelationshipNoprocs(batch) => {
                    let inbox = scheduler.dist_inbox_sender();
                    crate::driver::flush_dist_relationship_noprocs(&mut self.node, batch, &inbox)
                        .await;
                }
                WorkerDistOp::Unlinks(batch) => {
                    let inbox = scheduler.dist_inbox_sender();
                    crate::driver::flush_dist_unlinks(&mut self.node, batch, &inbox).await;
                }
                WorkerDistOp::NoprocReplies(batch) => {
                    let inbox = scheduler.dist_inbox_sender();
                    crate::driver::flush_dist_noproc_replies(&mut self.node, batch, &inbox).await;
                }
            }
        }
        if drained == limit {
            return drained;
        }
        let dynamic = self
            .dynamic_workers
            .as_ref()
            .map(|binding| binding.coordinator.clone());
        if let Some(dynamic) = dynamic {
            drained += self
                .flush_dynamic_worker_ops(scheduler, &dynamic, limit - drained)
                .await;
        }
        drained
    }

    async fn flush_dynamic_worker_ops(
        &mut self,
        scheduler: &mut Scheduler,
        coordinator: &DistributionWorkerCoordinatorLease,
        limit: usize,
    ) -> usize {
        if matches!(
            scheduler.arc_environment().halt_cell.get(),
            Some((_, dreamvm_sched::HaltKind::Immediate))
        ) {
            return self.retire_terminal_dynamic_worker_ops(scheduler, coordinator, limit);
        }
        if self.node.selected_dist_outbound_pending() {
            return 0;
        }
        let mut drained = 0;
        for _ in 0..limit {
            let Ok(op) = coordinator.try_recv() else {
                break;
            };
            drained += 1;
            match op {
                WorkerDistOp::Links(batch) => {
                    crate::driver::flush_dist_links(&mut self.node, batch, scheduler).await;
                }
                WorkerDistOp::Monitors(batch) => {
                    crate::driver::flush_dist_monitors(&mut self.node, batch, scheduler).await;
                }
                WorkerDistOp::Sends(batch) => {
                    crate::driver::flush_dist_sends(&mut self.node, batch).await;

                    return drained;
                }
                WorkerDistOp::Demonitors(batch) => {
                    let inbox = scheduler.dist_inbox_sender();
                    crate::driver::flush_dist_demonitors(&mut self.node, batch, &inbox).await;
                }

                WorkerDistOp::GroupLeaders(batch) => {
                    crate::driver::flush_dist_group_leaders(&mut self.node, batch, scheduler).await;
                    return drained;
                }
                WorkerDistOp::Exits(batch) => {
                    let inbox = scheduler.dist_inbox_sender();
                    crate::driver::flush_dist_exits(&mut self.node, batch, &inbox).await;
                }
                WorkerDistOp::SpawnRequests(batch) => {
                    crate::driver::flush_dist_spawn_requests(&mut self.node, batch, scheduler)
                        .await;

                    return drained;
                }
                WorkerDistOp::SpawnReplies(batch) => {
                    crate::driver::flush_dist_spawn_replies(&mut self.node, batch).await;

                    return drained;
                }
                WorkerDistOp::SpawnLinks(batch) => {
                    crate::driver::flush_dist_spawn_links(&mut self.node, batch, scheduler).await;
                }
                WorkerDistOp::SpawnMonitors(batch) => {
                    crate::driver::flush_dist_spawn_monitors(&mut self.node, batch, scheduler)
                        .await;
                }
                WorkerDistOp::LinkExits(batch) => {
                    let inbox = scheduler.dist_inbox_sender();
                    if let Some(batch) =
                        crate::driver::flush_dist_link_exits(&mut self.node, batch, &inbox).await
                    {
                        self.pending_link_exits = Some(batch);
                        return drained;
                    }
                }
                WorkerDistOp::RelationshipNoprocs(batch) => {
                    let inbox = scheduler.dist_inbox_sender();
                    crate::driver::flush_dist_relationship_noprocs(&mut self.node, batch, &inbox)
                        .await;
                }
                WorkerDistOp::Unlinks(batch) => {
                    let inbox = scheduler.dist_inbox_sender();
                    crate::driver::flush_dist_unlinks(&mut self.node, batch, &inbox).await;
                }
                WorkerDistOp::NoprocReplies(batch) => {
                    let inbox = scheduler.dist_inbox_sender();
                    crate::driver::flush_dist_noproc_replies(&mut self.node, batch, &inbox).await;
                }
            }
        }
        drained
    }

    fn retire_terminal_dynamic_worker_ops(
        &mut self,
        scheduler: &mut Scheduler,
        coordinator: &DistributionWorkerCoordinatorLease,
        limit: usize,
    ) -> usize {
        if !self.node.retire_selected_dist_terminal(scheduler) {
            return 0;
        }
        if let Some(batch) = self.pending_link_exits.take() {
            crate::driver::retire_terminal_link_exits(batch);
        }
        let mut drained = 0;
        for _ in 0..limit {
            let Ok(op) = coordinator.try_recv() else {
                break;
            };
            drained += 1;
            crate::driver::retire_terminal_worker_op(&mut self.node, op);
            if !self.node.retire_selected_dist_terminal(scheduler) {
                return drained;
            }
        }
        if coordinator.queued_count() == 0 {
            crate::driver::retire_terminal_primary_outbox(&mut self.node, scheduler);
        }
        drained
    }

    async fn drive_control(
        &mut self,
        scheduler: &mut Scheduler,
    ) -> Vec<std::sync::mpsc::SyncSender<Vec<erly_symbols::NodeName>>> {
        let mut peer_queries = Vec::new();
        let Some(control) = self.control.as_mut() else {
            return peer_queries;
        };
        while let Ok(request) = control.try_recv() {
            match request {
                DistributionControlRequest::Connect {
                    peer,
                    timeout,
                    reply,
                } => {
                    let result = if scheduler.dist_spawn_cleanup_peer_quarantined(&peer) {
                        Err(DistributionControlError::Node(
                            crate::NodeCoordError::NoConnection { peer },
                        ))
                    } else {
                        let pump = self.node.dial_requires_vm_progress();
                        crate::driver::maybe_pump_dial(
                            pump,
                            scheduler,
                            tokio::time::timeout(timeout, self.node.connect(&peer)),
                        )
                        .await
                        .map_err(|_| DistributionControlError::Timeout)
                        .and_then(|result| result.map_err(DistributionControlError::Node))
                    };
                    let _ = reply.send(result);
                }
                DistributionControlRequest::Disconnect { peer, reply } => {
                    let result = self
                        .node
                        .disconnect_and_fanout(&peer, &scheduler.dist_inbox_sender())
                        .await
                        .map_err(DistributionControlError::Node);
                    let _ = reply.send(result);
                }
                DistributionControlRequest::ConnectedNodes { reply } => {
                    peer_queries.push(reply);
                }
                DistributionControlRequest::SetLinkFault { from, mode, reply } => {
                    match mode {
                        Some(mode) => self.node.set_link_fault(from, mode),
                        None => self.node.clear_link_fault(&from),
                    }
                    let _ = reply.send(());
                }
            }
        }
        peer_queries
    }
}

impl DistributionWorkerRuntime {
    fn publish_ops(&mut self, scheduler: &mut Scheduler) {
        let _scope = self
            .context
            .as_ref()
            .map(dreamvm_alloc::AccountingContext::enter);
        let publication = publish_worker_ops(
            scheduler,
            self.node_name.as_ref(),
            &mut self.identity_installed,
            |op| self.ops.send(op).is_ok(),
        );
        if publication.published
            && let Some(notify) = &self.coordinator_notify
        {
            notify.notify_one();
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DynamicWorkerPublishOutcome {
    Ready,
    Backpressured,
}

impl DynamicDistributionWorkerRuntime {
    pub(crate) fn publish_ops(
        &mut self,
        scheduler: &mut Scheduler,
    ) -> Result<DynamicWorkerPublishOutcome, DistributionWorkerCoordinatorStopped> {
        // Upgrade before touching scheduler-owned queues. The retained strong
        // reference keeps the receiver alive across every destructive take.
        let coordinator = self.coordinator.coordinator()?;
        let mut published = false;
        if let Some(retained) = self.retained.take() {
            match coordinator.try_send(retained) {
                Ok(()) => published = true,
                Err(retained) => {
                    self.retained = Some(retained);
                    return Ok(DynamicWorkerPublishOutcome::Backpressured);
                }
            }
        }
        let publication = publish_worker_ops(
            scheduler,
            Some(&self.node_name),
            &mut self.identity_installed,
            |op| match coordinator.try_send(op) {
                Ok(()) => true,
                Err(op) => {
                    debug_assert!(self.retained.is_none());
                    self.retained = Some(op);
                    false
                }
            },
        );
        published |= publication.published;
        if published {
            self.coordinator_notify.notify_one();
        }
        Ok(if publication.backpressured {
            DynamicWorkerPublishOutcome::Backpressured
        } else {
            DynamicWorkerPublishOutcome::Ready
        })
    }
}

struct WorkerPublication {
    published: bool,
    backpressured: bool,
}

fn publish_worker_ops(
    scheduler: &mut Scheduler,
    _node_name: Option<&erly_symbols::NodeName>,
    identity_installed: &mut bool,
    mut send: impl FnMut(WorkerDistOp) -> bool,
) -> WorkerPublication {
    if !*identity_installed {
        // Every scheduler in the set shares the primary VM identity domain.
        // The activation owner publishes the complete node/creation snapshot
        // once; workers need no table-local alias or localization cache.
        *identity_installed = true;
    }
    let mut published = false;
    macro_rules! publish {
        ($op:expr) => {
            if !send($op) {
                return WorkerPublication {
                    published,
                    backpressured: true,
                };
            }
            published = true;
        };
    }
    let links = scheduler
        .dist_outbox()
        .take_links()
        .into_iter()
        .filter(|entry| scheduler.is_alive(&entry.local))
        .collect::<Vec<_>>();
    if !links.is_empty() {
        publish!(WorkerDistOp::Links(links));
    }

    let monitors = scheduler
        .dist_outbox()
        .take_monitors()
        .into_iter()
        .filter(|entry| scheduler.is_alive(&entry.watcher))
        .collect::<Vec<_>>();
    if !monitors.is_empty() {
        publish!(WorkerDistOp::Monitors(monitors));
    }

    let sends = scheduler.dist_outbox().take_sends();
    if !sends.is_empty() {
        publish!(WorkerDistOp::Sends(crate::driver::detach_owned_dist_sends(
            sends
        ),));
    }

    let demonitors = scheduler.dist_outbox().take_demonitors();
    if !demonitors.is_empty() {
        publish!(WorkerDistOp::Demonitors(demonitors));
    }

    {
        let controls = scheduler.dist_outbox().take_group_leaders();
        if !controls.is_empty() {
            publish!(WorkerDistOp::GroupLeaders(controls));
        }
    }

    let spawn_requests = scheduler.dist_outbox().take_spawn_requests();
    if !spawn_requests.is_empty() {
        publish!(WorkerDistOp::SpawnRequests(spawn_requests));
    }

    let spawn_replies = scheduler.dist_outbox().take_spawn_replies();
    if !spawn_replies.is_empty() {
        publish!(WorkerDistOp::SpawnReplies(spawn_replies));
    }

    // The existing worker FIFO returns after staging SpawnReplies and does
    // not consume later exits while that original reply remains pending.
    let exits = scheduler.dist_outbox().take_exits();
    if !exits.is_empty() {
        publish!(WorkerDistOp::Exits(exits));
    }

    let spawn_links = scheduler.dist_outbox().take_spawn_links();
    if !spawn_links.is_empty() {
        publish!(WorkerDistOp::SpawnLinks(
            crate::driver::detach_dist_spawn_links(spawn_links),
        ));
    }

    let spawn_monitors = scheduler.dist_outbox().take_spawn_monitors();
    if !spawn_monitors.is_empty() {
        publish!(WorkerDistOp::SpawnMonitors(spawn_monitors));
    }

    let relationship_noprocs = scheduler.dist_outbox().take_relationship_noprocs();
    if !relationship_noprocs.is_empty() {
        publish!(WorkerDistOp::RelationshipNoprocs(relationship_noprocs));
    }

    let link_exits = scheduler.dist_outbox().take_link_exits();
    if !link_exits.is_empty() {
        publish!(WorkerDistOp::LinkExits(link_exits));
    }

    let unlinks = scheduler.dist_outbox().take_unlinks();
    if !unlinks.is_empty() {
        publish!(WorkerDistOp::Unlinks(unlinks));
    }

    let noproc_replies = scheduler.take_pending_dist_replies();
    if !noproc_replies.is_empty() {
        publish!(WorkerDistOp::NoprocReplies(noproc_replies));
    }

    WorkerPublication {
        published,
        backpressured: false,
    }
}

impl SchedulerRuntimeService for DistributionWorkerRuntime {
    fn drive(&mut self, scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
        self.publish_ops(scheduler);
    }

    fn begin_shutdown(&mut self, scheduler: &mut Scheduler, _runtime: &tokio::runtime::Handle) {
        self.publish_ops(scheduler);
    }

    fn finish_shutdown(
        mut self: Box<Self>,
        scheduler: &mut Scheduler,
        _runtime: &tokio::runtime::Handle,
    ) {
        self.publish_ops(scheduler);
    }
}

fn trace_listener_event(event: Option<InboundListenerEvent>) {
    match event {
        Some(InboundListenerEvent::Accepted(peer)) => {
            tracing::debug!(%peer, "embedded distribution accepted peer");
        }
        Some(InboundListenerEvent::Rejected(error)) => {
            tracing::warn!(%error, "embedded inbound distribution handshake failed");
        }
        Some(InboundListenerEvent::TaskFailed(error)) => {
            tracing::warn!(%error, "embedded inbound listener task failed");
        }
        Some(InboundListenerEvent::Stopped) | None => {}
    }
}
