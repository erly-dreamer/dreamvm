//! Runtime ownership for one distributed node's network lifecycle.

use std::sync::{Arc, mpsc};
use std::time::Duration;

use dreamvm_host_runtime::SchedulerRuntimeService;
use dreamvm_sched::Scheduler;

use crate::driver::WorkerDistOp;
use crate::{DreamNode, EpmdLease, EpmdOwnership, InboundListenerEvent, InboundListenerTask};

const WORKER_DIST_OPS_PER_DRIVE: usize = 64;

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
    coordinator_notify: Option<Arc<tokio::sync::Notify>>,
    worker_node_name: Option<erly_symbols::NodeName>,
}

struct DistributionWorkerRuntime {
    ops: mpsc::Sender<WorkerDistOp>,
    coordinator_notify: Option<Arc<tokio::sync::Notify>>,
    node_name: Option<erly_symbols::NodeName>,
    identity_installed: bool,
}

enum DistributionControlRequest {
    Connect {
        peer: erly_symbols::NodeName,
        timeout: Duration,
        reply: std::sync::mpsc::SyncSender<Result<(), DistributionControlError>>,
    },
    Disconnect {
        peer: erly_symbols::NodeName,
        reply: std::sync::mpsc::SyncSender<()>,
    },
    ConnectedNodes {
        reply: std::sync::mpsc::SyncSender<Vec<erly_symbols::NodeName>>,
    },
    /// Install (`Some`) or clear (`None`) an inbound message fault for frames
    /// arriving from `from`. Testing-experience pillar 2.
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
        })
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
        let (worker_ops_tx, worker_ops_rx) = mpsc::channel();
        Self {
            node,
            listener: InboundListenerTask::new(),
            epmd,
            accepting: true,
            control: None,
            worker_ops_tx,
            worker_ops_rx,
            coordinator_notify: None,
            worker_node_name: None,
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

    /// Publish the static node identity which sibling process tables inherit
    /// when their service instances begin driving.
    pub(crate) fn set_worker_node_name(&mut self, node: erly_symbols::NodeName) {
        self.worker_node_name = Some(node);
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
        if !self.accepting {
            return;
        }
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
    /// disconnects every peer, and finally stops an owned EPMD task. Consuming
    /// the runtime prevents later work from accidentally restarting its listener.
    pub async fn finish_shutdown(mut self) {
        self.begin_shutdown().await;
        self.node.stop_listening();
        for peer in self.node.nodes_connected() {
            self.node.disconnect(&peer).await;
        }
        if let Some(epmd) = self.epmd.take() {
            epmd.shutdown().await;
        }
    }
}

impl SchedulerRuntimeService for DistributionRuntime {
    fn worker_service(&mut self) -> Option<Box<dyn SchedulerRuntimeService>> {
        Some(Box::new(DistributionWorkerRuntime {
            ops: self.worker_ops_tx.clone(),
            coordinator_notify: self.coordinator_notify.clone(),
            node_name: self.worker_node_name.clone(),
            identity_installed: false,
        }))
    }

    fn drive(&mut self, scheduler: &mut Scheduler, runtime: &tokio::runtime::Handle) {
        runtime.block_on(async {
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
        });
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
        runtime.block_on(async {
            // Worker services have finished before the primary service reaches
            // this point. Flush their final detached batches while the peer
            // pool and registered node identity are still alive.
            distribution.flush_worker_ops(scheduler, usize::MAX).await;
            distribution.finish_shutdown().await;
        });
    }

    fn abort(self: Box<Self>, _scheduler: &mut Scheduler, runtime: &tokio::runtime::Handle) {
        let mut distribution = *self;
        distribution.abort_listener();
        runtime.block_on(distribution.finish_shutdown());
    }
}

impl DistributionRuntime {
    async fn flush_worker_ops(&mut self, scheduler: &mut Scheduler, limit: usize) {
        for _ in 0..limit {
            let Ok(op) = self.worker_ops_rx.try_recv() else {
                break;
            };
            match op {
                WorkerDistOp::Links(batch) => {
                    crate::driver::flush_dist_links(&mut self.node, batch, scheduler).await;
                }
                WorkerDistOp::Monitors(batch) => {
                    crate::driver::flush_dist_monitors(&mut self.node, batch, scheduler).await;
                }
                WorkerDistOp::Sends(batch) => {
                    let atom_table = scheduler.arc_atom_table();
                    crate::driver::flush_dist_sends(&mut self.node, batch, &atom_table).await;
                }
                WorkerDistOp::Demonitors(batch) => {
                    crate::driver::flush_dist_demonitors(&mut self.node, batch).await;
                }
                WorkerDistOp::Exits(batch) => {
                    crate::driver::flush_dist_exits(&mut self.node, batch).await;
                }
                WorkerDistOp::SpawnRequests(batch) => {
                    crate::driver::flush_dist_spawn_requests(&mut self.node, batch, scheduler)
                        .await;
                }
                WorkerDistOp::SpawnReplies(batch) => {
                    crate::driver::flush_dist_spawn_replies(&mut self.node, batch).await;
                }
                WorkerDistOp::SpawnLinks(batch) => {
                    crate::driver::flush_dist_spawn_links(&mut self.node, batch, scheduler).await;
                }
                WorkerDistOp::LinkExits(batch) => {
                    crate::driver::flush_dist_link_exits(&mut self.node, batch).await;
                }
                WorkerDistOp::RelationshipNoprocs(batch) => {
                    crate::driver::flush_dist_relationship_noprocs(&mut self.node, batch).await;
                }
                WorkerDistOp::Unlinks(batch) => {
                    crate::driver::flush_dist_unlinks(&mut self.node, batch).await;
                }
                WorkerDistOp::NoprocReplies(batch) => {
                    crate::driver::flush_dist_noproc_replies(&mut self.node, batch).await;
                }
            }
        }
    }

    async fn drive_control(
        &mut self,
        scheduler: &Scheduler,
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
                    let result = if scheduler
                        .process_table()
                        .dist_spawn_cleanup_peer_quarantined(&peer)
                    {
                        Err(DistributionControlError::Node(
                            crate::NodeCoordError::NoConnection { peer },
                        ))
                    } else {
                        tokio::time::timeout(timeout, self.node.connect(&peer))
                            .await
                            .map_err(|_| DistributionControlError::Timeout)
                            .and_then(|result| result.map_err(DistributionControlError::Node))
                    };
                    let _ = reply.send(result);
                }
                DistributionControlRequest::Disconnect { peer, reply } => {
                    self.node
                        .disconnect_and_fanout(&peer, &scheduler.dist_inbox_sender())
                        .await;
                    let _ = reply.send(());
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
        if !self.identity_installed {
            if let Some(node) = &self.node_name {
                scheduler.assign_live_node(node.clone());
                let node_atom = erly_symbols::Atom::from_utf8(node.as_str().as_bytes())
                    .expect("a validated node name always fits in a BEAM atom");
                scheduler.process_table_mut().set_wire_node_alias(node_atom);
            }
            self.identity_installed = true;
        }
        let mut published = false;
        let links = scheduler
            .process_table_mut()
            .take_pending_dist_links()
            .into_iter()
            .filter(|entry| scheduler.process_table().is_alive(&entry.local))
            .collect::<Vec<_>>();
        if !links.is_empty() {
            published |= self.ops.send(WorkerDistOp::Links(links)).is_ok();
        }

        let monitors = scheduler
            .process_table_mut()
            .take_pending_dist_monitors()
            .into_iter()
            .filter(|entry| scheduler.process_table().is_alive(&entry.watcher))
            .collect::<Vec<_>>();
        if !monitors.is_empty() {
            published |= self.ops.send(WorkerDistOp::Monitors(monitors)).is_ok();
        }

        let sends = scheduler.process_table_mut().take_pending_dist_sends();
        if !sends.is_empty() {
            published |= self
                .ops
                .send(WorkerDistOp::Sends(crate::driver::detach_dist_sends(sends)))
                .is_ok();
        }

        let demonitors = scheduler.process_table_mut().take_pending_dist_demonitors();
        if !demonitors.is_empty() {
            published |= self.ops.send(WorkerDistOp::Demonitors(demonitors)).is_ok();
        }

        let exits = scheduler.process_table_mut().take_pending_dist_exits();
        if !exits.is_empty() {
            published |= self.ops.send(WorkerDistOp::Exits(exits)).is_ok();
        }

        let spawn_requests = scheduler
            .process_table_mut()
            .take_pending_dist_spawn_requests();
        if !spawn_requests.is_empty() {
            published |= self
                .ops
                .send(WorkerDistOp::SpawnRequests(spawn_requests))
                .is_ok();
        }

        let spawn_replies = scheduler
            .process_table_mut()
            .take_pending_dist_spawn_req_replies();
        if !spawn_replies.is_empty() {
            published |= self
                .ops
                .send(WorkerDistOp::SpawnReplies(spawn_replies))
                .is_ok();
        }

        let spawn_links = scheduler
            .process_table_mut()
            .take_pending_dist_spawn_links();
        if !spawn_links.is_empty() {
            published |= self
                .ops
                .send(WorkerDistOp::SpawnLinks(
                    crate::driver::detach_dist_spawn_links(spawn_links),
                ))
                .is_ok();
        }

        let relationship_noprocs = scheduler
            .process_table_mut()
            .take_pending_dist_relationship_noprocs();
        if !relationship_noprocs.is_empty() {
            published |= self
                .ops
                .send(WorkerDistOp::RelationshipNoprocs(relationship_noprocs))
                .is_ok();
        }

        let link_exits = scheduler.process_table_mut().take_pending_dist_link_exits();
        if !link_exits.is_empty() {
            published |= self.ops.send(WorkerDistOp::LinkExits(link_exits)).is_ok();
        }

        let unlinks = scheduler.process_table_mut().take_pending_dist_unlinks();
        if !unlinks.is_empty() {
            published |= self.ops.send(WorkerDistOp::Unlinks(unlinks)).is_ok();
        }

        let noproc_replies = scheduler.take_pending_dist_replies();
        if !noproc_replies.is_empty() {
            published |= self
                .ops
                .send(WorkerDistOp::NoprocReplies(noproc_replies))
                .is_ok();
        }

        if published && let Some(notify) = &self.coordinator_notify {
            notify.notify_one();
        }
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

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use dreamvm_atom_table::AtomTable;
    use dreamvm_process::{
        DistSpawnLinkOutcome, ExitReason, PendingDistMonitor, PendingDistRelationshipNoproc,
        PendingDistSpawnLink, PendingDistSpawnReply, PendingDistSpawnRequest, SpawnOpts,
    };
    use dreamvm_resources::DistEvent;
    use dreamvm_sched::Scheduler;
    use dreamvm_term::{OffHeapTerm, Term};
    use erly_symbols::{Atom, NodeName, Pid, Ref};

    use super::DistributionWorkerRuntime;
    use crate::driver::WorkerDistOp;

    #[test]
    fn watcher_exit_after_publication_queues_ordered_demonitor() {
        let mut scheduler =
            Scheduler::new(AtomTable::default(), dreamvm_bif_erlang::BifTable::new());
        let target = Pid::new("peer@host".parse().unwrap(), 9, 0, 1);
        let ref_ = Ref::new("dream@host".parse().unwrap(), 0, &[71]).unwrap();
        let watcher = scheduler.process_table_mut().spawn(SpawnOpts::default());
        scheduler
            .process_table_mut()
            .set_wire_node_alias(Atom::known("dream@host"));
        scheduler
            .process_table_mut()
            .get_mut(&watcher)
            .unwrap()
            .rare_mut()
            .monitors_out
            .insert(ref_.clone(), target.clone());
        scheduler
            .process_table_mut()
            .pending_dist_monitors
            .push(PendingDistMonitor {
                target_node: NodeName::parse(target.node().as_str()).unwrap(),
                watcher: watcher.clone(),
                target: target.clone(),
                ref_: ref_.clone(),
                watched_name: None,
            });

        let (ops, queued) = mpsc::channel();
        let mut worker = DistributionWorkerRuntime {
            ops,
            coordinator_notify: None,
            node_name: Some(NodeName::parse("dream@host").unwrap()),
            identity_installed: true,
        };
        worker.publish_ops(&mut scheduler);

        scheduler
            .process_table_mut()
            .exit_process(&watcher, ExitReason::Normal);
        worker.publish_ops(&mut scheduler);

        let WorkerDistOp::Monitors(monitors) = queued.recv_timeout(Duration::from_secs(1)).unwrap()
        else {
            panic!("monitor setup must stay first in the worker FIFO");
        };
        assert_eq!(monitors.len(), 1);
        assert_eq!(monitors[0].ref_, ref_);
        let WorkerDistOp::Demonitors(demonitors) =
            queued.recv_timeout(Duration::from_secs(1)).unwrap()
        else {
            panic!("watcher cleanup must follow monitor setup in the worker FIFO");
        };
        assert_eq!(demonitors.len(), 1);
        assert_eq!(demonitors[0].ref_, ref_);
        assert_eq!(demonitors[0].target, target);
        let WorkerDistOp::LinkExits(link_exits) =
            queued.recv_timeout(Duration::from_secs(1)).unwrap()
        else {
            panic!("process link cleanup must follow monitor teardown in the worker FIFO");
        };
        assert_eq!(link_exits.len(), 1);
        assert_eq!(link_exits[0].pid, watcher);
        assert!(queued.try_recv().is_err());
    }

    #[test]
    fn worker_publishes_remote_monitor_setup_failure() {
        let mut scheduler =
            Scheduler::new(AtomTable::default(), dreamvm_bif_erlang::BifTable::new());
        let local = Pid::new("dream@host".parse().unwrap(), 19, 0, 0);
        let watcher = Pid::new("peer@host".parse().unwrap(), 7, 0, 1);
        let ref_ = Ref::new("peer@host".parse().unwrap(), 1, &[72]).unwrap();
        scheduler
            .process_table_mut()
            .pending_dist_relationship_noprocs
            .push(PendingDistRelationshipNoproc::Monitor {
                local: local.clone(),
                watcher: watcher.clone(),
                ref_: ref_.clone(),
            });

        let (ops, queued) = mpsc::channel();
        let mut worker = DistributionWorkerRuntime {
            ops,
            coordinator_notify: None,
            node_name: Some(NodeName::parse("dream@host").unwrap()),
            identity_installed: true,
        };
        worker.publish_ops(&mut scheduler);

        let WorkerDistOp::RelationshipNoprocs(entries) =
            queued.recv_timeout(Duration::from_secs(1)).unwrap()
        else {
            panic!("worker must publish the target-side monitor failure");
        };
        assert_eq!(
            entries,
            vec![PendingDistRelationshipNoproc::Monitor {
                local,
                watcher,
                ref_,
            }]
        );
    }

    #[test]
    fn worker_publishes_spawn_and_noproc_lifecycle_in_coordinator_order() {
        let mut scheduler =
            Scheduler::new(AtomTable::default(), dreamvm_bif_erlang::BifTable::new());
        let peer = NodeName::parse("peer@host").unwrap();
        let requester = Pid::new("dream@host".parse().unwrap(), 19, 0, 0);
        let child = Pid::new("peer@host".parse().unwrap(), 7, 0, 1);
        let request_ref = Ref::new("dream@host".parse().unwrap(), 0, &[73]).unwrap();
        scheduler
            .process_table_mut()
            .pending_dist_spawn_requests
            .push(PendingDistSpawnRequest {
                target_node: peer.clone(),
                from: requester.clone(),
                group_leader: requester.clone(),
                module: Atom::known("erlang"),
                function: Atom::known("node"),
                arity: 0,
                args: OffHeapTerm::detach(&Term::nil()),
                request_ref: request_ref.clone(),
                link: true,
                monitor: false,
            });
        scheduler
            .process_table_mut()
            .pending_dist_spawn_req_replies
            .push(PendingDistSpawnReply {
                peer_node: peer.clone(),
                to: child.clone(),
                request_id: request_ref,
                result: Some(requester.clone()),
                error_reason: String::new(),
                link_setup: true,
                monitor_setup: false,
            });
        scheduler
            .process_table_mut()
            .pending_dist_spawn_links
            .push(PendingDistSpawnLink {
                peer_node: peer,
                requester,
                child,
                outcome: DistSpawnLinkOutcome::Exit(Term::atom(Atom::known("abandoned"))),
            });
        scheduler.apply_dist_events(vec![DistEvent::MonitorP {
            to: dreamvm_term::Pid::new(Pid::new("dream@host".parse().unwrap(), 88, 0, 0)),
            ref_: dreamvm_term::Ref::new(Ref::new("peer@host".parse().unwrap(), 1, &[91]).unwrap()),
            by: dreamvm_term::Pid::new(Pid::new("peer@host".parse().unwrap(), 9, 0, 1)),
        }]);

        let (ops, queued) = mpsc::channel();
        let mut worker = DistributionWorkerRuntime {
            ops,
            coordinator_notify: None,
            node_name: Some(NodeName::parse("dream@host").unwrap()),
            identity_installed: true,
        };
        worker.publish_ops(&mut scheduler);

        assert!(matches!(
            queued.recv_timeout(Duration::from_secs(1)).unwrap(),
            WorkerDistOp::SpawnRequests(_)
        ));
        assert!(matches!(
            queued.recv_timeout(Duration::from_secs(1)).unwrap(),
            WorkerDistOp::SpawnReplies(_)
        ));
        let WorkerDistOp::SpawnLinks(entries) =
            queued.recv_timeout(Duration::from_secs(1)).unwrap()
        else {
            panic!("spawn link reconciliation must follow its reply");
        };
        assert_eq!(entries.len(), 1);
        assert!(matches!(
            queued.recv_timeout(Duration::from_secs(1)).unwrap(),
            WorkerDistOp::NoprocReplies(_)
        ));
        assert!(queued.try_recv().is_err());
    }
}
