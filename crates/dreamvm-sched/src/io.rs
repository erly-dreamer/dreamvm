//! Per-scheduler I/O glue -- `SchedulerIo`.
//!
//! Groups the state that belongs to the scheduler's I/O surface rather than
//! the shared process kernel or VM environment:
//!
//! - `port_table`: the port ownership registry.
//! - `dist_inbox_tx` / `dist_inbox_rx`: the dist-to-scheduler event channel.
//! - `dist_inbox_notify`: the wake signal for the daemon's idle select.
//! - `pending_dist_replies`: pending `DOP_MONITOR_P_EXIT(noproc)` wire replies.
//! - `pending_halt`: pending halt code from `init:stop/{0,1}` or `init:reboot/0`.
//! - `pending_node_termination`: node-down surfaced by auxiliary exit cleanup.
//! - `module_load_intents`: exact host and spawn continuations parked on autoload.
//!
//! Host ingress, native hosts, process queries, and reply capabilities live in
//! `ProcessKernel`. `SchedulerIo` retains only BEAM-engine I/O state.

use std::collections::HashMap;
#[cfg(feature = "term-heap-kernel-migration")]
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
#[cfg(feature = "term-heap-kernel-migration")]
use std::sync::Mutex;

use dreamvm_node_substrate::NativeApplyPending;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_node_substrate::{
    SelectedApplyMfaSource, SelectedNativeApplyFunSource, SelectedNativeApplyFunTarget,
};
use dreamvm_port::{PortIdGenerator, PortTable};
use dreamvm_process::RoutedPidSignal;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::ArrivalWakeNotice;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_resources::cross_sched::{OwnedBatchDrain, PreparedOwnedBatch};
use dreamvm_resources::cross_sched::{
    Channel, CrossSchedSignal, Receiver as CrossSchedReceiver, Sender as CrossSchedSender,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_resources::os_signal_inbox::{SelectedOsSignalDelivery, SelectedOsSignalFrontClaim};
use dreamvm_resources::{DistInbox, DistInboxReceiver, DistInboxSender};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::OffHeapTerm;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedTerm;
use dreamvm_term::{Pid as DreamPid, Ref as DreamRef, VmIdentityDomain};

use crate::NoprocReply;
use crate::autoload::{AutoloadCompletion, AutoloadPrepared, ModuleLoadIntentId};
use crate::code_service::CodeOperationPrepared;

/// Semantic selected trace-delivery marker built only after every physical
/// scheduler has crossed the request's ingress boundary.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct SelectedTraceDeliveredMessage {
    pub(crate) target: dreamvm_process::SelectedTraceDeliveredTarget,
    pub(crate) reference: DreamRef,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl dreamvm_nif::Encode for SelectedTraceDeliveredMessage {
    fn selected_owned_role_count(&self) -> usize {
        0
    }

    fn encode_selected<'build>(
        &self,
        context: &mut dreamvm_nif::SelectedEncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        let tag = context.atom(erly_symbols::Atom::known("trace_delivered"))?;
        let target = match &self.target {
            dreamvm_process::SelectedTraceDeliveredTarget::All => {
                context.atom(erly_symbols::Atom::known("all"))?
            }
            dreamvm_process::SelectedTraceDeliveredTarget::Process(pid) => {
                context.pid(pid.clone())?
            }
        };
        let reference = context.reference(self.reference.clone())?;
        context.tuple(&[tag, target, reference])
    }
}

/// One retryable stage after a selected trace barrier completes successfully.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum SelectedTraceDeliveredMarkerState {
    Pending(Arc<SelectedTraceDeliveredResult>),
    Source {
        route: dreamvm_process::PreparedResidentDeliveryRoute,
        source: SelectedTraceDeliveredMessage,
    },
    Build {
        route: dreamvm_process::PreparedResidentDeliveryRoute,
        owned: Vec<OwnedTerm>,
        plan: dreamvm_term::PreparedTermBuildPlan,
    },
    Owned {
        route: dreamvm_process::PreparedResidentDeliveryRoute,
        message: OwnedTerm,
    },
    Staged {
        route: dreamvm_process::PreparedResidentDeliveryRoute,
        message: dreamvm_process::ResidentStagedMessage,
    },
    Prepared {
        publication: dreamvm_process::PreparedResidentSignalDelivery,
    },
}

/// Scheduler-owned completion which retains the exact marker across every
/// recoverable materialization and stable-ingress publication refusal.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct SelectedTraceDeliveredCompletion {
    pub(crate) state: Option<SelectedTraceDeliveredMarkerState>,
}

/// Immutable semantic result shared by participant tokens and the completion.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct SelectedTraceDeliveredResult {
    pub(crate) failed: AtomicBool,
    pub(crate) caller: DreamPid,
    pub(crate) target: dreamvm_process::SelectedTraceDeliveredTarget,
    pub(crate) reference: DreamRef,
}

/// Shared countdown for one purpose-specific selected trace barrier.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct SelectedTraceDeliveredBarrier {
    remaining: AtomicUsize,
    result: Arc<SelectedTraceDeliveredResult>,
    completion_tx: CrossSchedSender<SelectedTraceDeliveredCompletion>,
    completion_notify: Arc<tokio::sync::Notify>,
    completion: Mutex<Option<PreparedOwnedBatch<SelectedTraceDeliveredCompletion>>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedTraceDeliveredBarrier {
    fn settle(&self, succeeded: bool) {
        if !succeeded {
            self.result.failed.store(true, Ordering::Release);
        }
        let previous = self.remaining.fetch_sub(1, Ordering::AcqRel);
        debug_assert!(previous > 0, "one trace barrier token settles once");
        if previous != 1 {
            return;
        }
        let batch = self
            .completion
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("the last trace barrier token owns one completion");
        if self.completion_tx.commit_prepared(batch).is_ok() {
            self.completion_notify.notify_one();
        }
    }
}

/// Move-only participation authority for one physical scheduler.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct SelectedTraceDeliveredParticipant {
    barrier: Option<Arc<SelectedTraceDeliveredBarrier>>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedTraceDeliveredParticipant {
    pub(crate) fn acknowledge(mut self) {
        if let Some(barrier) = self.barrier.take() {
            barrier.settle(true);
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for SelectedTraceDeliveredParticipant {
    fn drop(&mut self) {
        if let Some(barrier) = self.barrier.take() {
            barrier.settle(false);
        }
    }
}

/// One physical destination for selected trace-barrier participation.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone)]
pub(crate) struct SelectedTraceDeliveredRoute {
    pub(crate) sender: CrossSchedSender<SelectedTraceDeliveredParticipant>,
    pub(crate) notify: Arc<tokio::sync::Notify>,
}

/// Origin request retained until one token has been admitted to every route.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct SelectedTraceDeliveredStart {
    request: Option<dreamvm_process::SelectedTraceDeliveredRequest>,
    barrier: Option<Arc<SelectedTraceDeliveredBarrier>>,
    next_route: usize,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedTraceDeliveredStart {
    pub(crate) fn new(request: dreamvm_process::SelectedTraceDeliveredRequest) -> Self {
        Self {
            request: Some(request),
            barrier: None,
            next_route: 0,
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) type SelectedTraceDeliveredStartBatch =
    PreparedOwnedBatch<SelectedTraceDeliveredStart>;

/// Test-only causal counts for one scheduler's selected trace barriers.
#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SelectedTraceDeliveredObservation {
    pub barriers_armed: usize,
    pub participants_admitted: usize,
    pub participants_acknowledged: usize,
    pub allocation_retries: usize,
    pub markers_committed: usize,
    pub failed_retirements: usize,
    pub missing_caller_retirements: usize,
}

/// Semantic `{notify, Signal}` source retained before selected materialization.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct SelectedOsSignalMessage {
    pub(crate) signal: erly_symbols::Atom,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl dreamvm_nif::Encode for SelectedOsSignalMessage {
    fn selected_owned_role_count(&self) -> usize {
        0
    }

    fn encode_selected<'build>(
        &self,
        context: &mut dreamvm_nif::SelectedEncodeContext<'build, '_>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        let notify = context.atom(erly_symbols::Atom::known("notify"))?;
        let signal = context.atom(self.signal.clone())?;
        context.tuple(&[notify, signal])
    }
}

/// One bounded selected OS-signal recipient transaction.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum PendingSelectedOsSignalState {
    Source {
        delivery: SelectedOsSignalDelivery,
        source: SelectedOsSignalMessage,
    },
    Build {
        delivery: SelectedOsSignalDelivery,
        route: dreamvm_process::PreparedResidentDeliveryRoute,
        owned: Vec<OwnedTerm>,
        plan: dreamvm_term::PreparedTermBuildPlan,
    },
    Owned {
        delivery: SelectedOsSignalDelivery,
        route: dreamvm_process::PreparedResidentDeliveryRoute,
        message: OwnedTerm,
    },
    Staged {
        delivery: SelectedOsSignalDelivery,
        route: dreamvm_process::PreparedResidentDeliveryRoute,
        message: dreamvm_process::ResidentStagedMessage,
    },
    Prepared {
        delivery: SelectedOsSignalDelivery,
        publication: dreamvm_process::PreparedResidentSignalDelivery,
    },
}

/// Exact VM-global signal-front claim and its current bounded delivery stage.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct PendingSelectedOsSignalFanout {
    pub(crate) claim: Option<SelectedOsSignalFrontClaim>,
    pub(crate) state: Option<PendingSelectedOsSignalState>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for PendingSelectedOsSignalFanout {
    fn drop(&mut self) {
        if let Some(state) = self.state.take()
            && let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(state)))
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
        // The claim drops after its staged owner is contained. Its Drop only
        // releases the VM-global front id; queue-owned suffix progress remains.
    }
}

/// One selected native fun application retained at the HostOp FIFO head.
///
/// Each state owns its predecessor's complete semantic authority. A rejected
/// preparation, private owner build, or child admission restores the exact
/// state without decoding ETF again or reconstructing a runtime term.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct PendingSelectedNativeApplyFun {
    pub(crate) state: PendingSelectedNativeApplyFunState,
    pub(crate) route: ApplyResultRoute,
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum PendingSelectedNativeApplyFunState {
    Source(SelectedNativeApplyFunSource),
    Build {
        target: SelectedNativeApplyFunTarget,
        remaining: Vec<dreamvm_etf::SelectedEtfTermBuildRecipe>,
        current: Option<(Vec<OwnedTerm>, dreamvm_term::PreparedTermBuildPlan)>,
        values: Vec<OwnedTerm>,
    },
    Ready {
        target: SelectedNativeApplyFunTarget,
        values: Vec<OwnedTerm>,
    },
    Spawn(crate::task::PreparedResidentFiberEval),
}

/// One selected MFA application retained at the HostOp FIFO head.
///
/// The source is rootless until the scheduler prepares each argument recipe.
/// Every later state owns the complete predecessor authority, including the
/// result route, so allocation or child-admission refusal cannot let a later
/// HostOp overtake this application.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct PendingSelectedApplyMfa {
    pub(crate) state: PendingSelectedApplyMfaState,
    pub(crate) route: ApplyResultRoute,
}

#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum PendingSelectedApplyMfaState {
    Source(SelectedApplyMfaSource),
    Build {
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        remaining: Vec<dreamvm_etf::SelectedEtfTermBuildRecipe>,
        current: Option<(Vec<OwnedTerm>, dreamvm_term::PreparedTermBuildPlan)>,
        arguments: Vec<OwnedTerm>,
    },
    Ready {
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        arguments: Vec<OwnedTerm>,
    },
    Spawn(crate::task::PreparedResidentFiberEval),
}

/// One provider-quiescence result returning to its old-owner scheduler.
///
/// The provider source remains typed and move-only across the off-thread
/// boundary. The scheduler either installs it in the exact caller task or
/// drops it, which restores the pre-cutoff active mode.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct SelectedInetControlQuiesced {
    pub(crate) caller: DreamPid,
    pub(crate) new_owner: DreamPid,
    pub(crate) source: Box<dyn dreamvm_resources::inet_control::SelectedQuiescedInetControlSource>,
    pub(crate) ack: dreamvm_resources::inet_control::SelectedInetControlAck,
}

/// Quiesced inet transfers retained through one fresh delivery-registry drain.
///
/// `fresh_socket_drain_started` is deliberately separate from the generic
/// retained-delivery cursor. A cursor that predates the quiescence barrier may
/// have to finish first, but completing it does not prove that the registry was
/// drained after the reader published quiescence.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct PendingSelectedInetControlQuiescence {
    pub(crate) completions: OwnedBatchDrain<SelectedInetControlQuiesced>,
    pub(crate) delivery_barrier: SelectedInetControlDeliveryBarrier,
}

/// Phase gate for the live-registry drain that follows reader quiescence.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Default)]
pub(crate) struct SelectedInetControlDeliveryBarrier {
    fresh_socket_drain_started: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedInetControlDeliveryBarrier {
    pub(crate) fn begin_ordinary_pass(&mut self, retained_suffix: bool) {
        if !retained_suffix {
            self.fresh_socket_drain_started = true;
        }
    }

    pub(crate) fn needs_followup_pass(&self, retained_suffix: bool) -> bool {
        !self.fresh_socket_drain_started && !retained_suffix
    }

    pub(crate) fn begin_followup_pass(&mut self) {
        assert!(
            !self.fresh_socket_drain_started,
            "the post-quiescence registry drain starts exactly once"
        );
        self.fresh_socket_drain_started = true;
    }

    pub(crate) fn allows_settlement(&self, retained_suffix: bool) -> bool {
        self.fresh_socket_drain_started && !retained_suffix
    }
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod selected_inet_control_barrier_tests {
    use super::SelectedInetControlDeliveryBarrier;

    #[test]
    fn quiescence_without_an_old_suffix_marks_the_ordinary_pass_fresh() {
        let mut barrier = SelectedInetControlDeliveryBarrier::default();

        barrier.begin_ordinary_pass(false);

        assert!(!barrier.needs_followup_pass(false));
        assert!(barrier.allows_settlement(false));
        assert!(!barrier.allows_settlement(true));
    }

    #[test]
    fn quiescence_behind_an_old_suffix_requires_a_fresh_followup_pass() {
        let mut barrier = SelectedInetControlDeliveryBarrier::default();

        // An older admission-failure suffix is retried first. The reader's
        // final pre-quiescence delivery can already be waiting in the live
        // registry, so clearing this suffix cannot authorize settlement.
        barrier.begin_ordinary_pass(true);
        assert!(!barrier.allows_settlement(true));

        // Once the old suffix clears, the completion remains staged while a
        // fresh registry drain begins. A refusal in that fresh batch still
        // blocks settlement until its exact retained suffix is admitted.
        assert!(barrier.needs_followup_pass(false));
        barrier.begin_followup_pass();
        assert!(!barrier.allows_settlement(true));
        assert!(barrier.allows_settlement(false));
    }
}

pub(crate) type DistInboxRoutes = Arc<Vec<(DistInboxSender, Arc<tokio::sync::Notify>)>>;

/// Exact selected socket-delivery FIFO retained across admission retries.
///
/// `remaining` is the untouched suffix of one destructive registry drain.
/// Restoring `front` is allocation-free, so a destination placeholder refusal
/// cannot lose or replay the current delivery and cannot let a later delivery
/// overtake it.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub(crate) struct PendingSelectedSocketDeliveries {
    front: Option<dreamvm_resources::socket_delivery::PendingDelivery>,
    remaining: std::vec::IntoIter<dreamvm_resources::socket_delivery::PendingDelivery>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PendingSelectedSocketDeliveries {
    pub(crate) fn from_drained(
        deliveries: Vec<dreamvm_resources::socket_delivery::PendingDelivery>,
    ) -> Self {
        Self {
            front: None,
            remaining: deliveries.into_iter(),
        }
    }

    pub(crate) fn restore_front(
        &mut self,
        delivery: dreamvm_resources::socket_delivery::PendingDelivery,
    ) {
        assert!(
            self.front.is_none(),
            "a selected socket retry restores one claimed FIFO head"
        );
        self.front = Some(delivery);
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Iterator for PendingSelectedSocketDeliveries {
    type Item = dreamvm_resources::socket_delivery::PendingDelivery;

    fn next(&mut self) -> Option<Self::Item> {
        self.front.take().or_else(|| self.remaining.next())
    }
}

/// One process subscription retained by a selected node-up fan-out.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug, Clone)]
pub(crate) struct SelectedNodeUpSubscriber {
    pub(crate) pid: DreamPid,
    pub(crate) opts: dreamvm_process::MonitorNodesOpts,
}

/// Durable cursor for one selected `NodeUp` or `NodeUpShard` FIFO head.
///
/// The complete subscriber snapshot and optional `net_kernel` destination are
/// captured before the first sibling or mailbox publication. Each scheduler
/// pass advances one sibling route or one mailbox destination, so allocation
/// retry cannot replay an earlier node-up notification.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub(crate) struct PendingSelectedNodeUpFanout {
    pub(crate) node: erly_symbols::NodeName,
    pub(crate) connection_id: Option<u64>,
    pub(crate) is_hidden: bool,
    pub(crate) next_route: usize,
    pub(crate) route_end: usize,
    pub(crate) subscribers: Vec<SelectedNodeUpSubscriber>,
    pub(crate) next_subscriber: usize,
    pub(crate) net_kernel: Option<DreamPid>,
}

/// Durable cursor for one selected busy-dist down-crossing.
///
/// The primary retains every sibling route and this scheduler's exact parked
/// sender snapshot before publishing the first effect. One pass advances one
/// route or one sender so a failed wake reservation cannot replay an earlier
/// resume.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub(crate) struct PendingSelectedDistPortResume {
    pub(crate) dist_port: dreamvm_term::Port,
    pub(crate) next_route: usize,
    pub(crate) route_end: usize,
    pub(crate) senders: Vec<DreamPid>,
    pub(crate) next_sender: usize,
}

/// One exact `monitor_node` delivery retained by selected node-down.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug, Clone)]
pub(crate) struct SelectedNodeMonitorDown {
    pub(crate) pid: DreamPid,
}

/// One live selected distributed-spawn reply owned by a disconnected peer.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Debug, Clone)]
pub(crate) struct SelectedNodeDownSpawnReply {
    pub(crate) requester: DreamPid,
    pub(crate) request_ref: dreamvm_term::Ref,
}

/// Durable non-spawn transaction for one selected node-down FIFO head.
///
/// The connection snapshot remains in the `DistEvent` itself. This holder
/// retains scheduler-local relationship backstops and observer subscriptions
/// before the first effect, then advances one exact destination per pass.
#[cfg(feature = "term-heap-kernel-migration")]
#[doc(hidden)]
pub(crate) struct PendingSelectedNodeDownFanout {
    pub(crate) node: erly_symbols::NodeName,
    pub(crate) cause: dreamvm_resources::DistInboxNodeDownCause,
    pub(crate) is_hidden: bool,
    pub(crate) notify_node_observers: bool,
    pub(crate) primary: bool,
    pub(crate) connection_links: std::sync::Arc<[(DreamPid, DreamPid)]>,
    pub(crate) next_connection_link: usize,
    pub(crate) next_connection_monitor: usize,
    pub(crate) backstop_links: Vec<(DreamPid, DreamPid)>,
    pub(crate) next_backstop_link: usize,
    pub(crate) pending_spawn_monitors: Vec<dreamvm_process::PendingDistSpawnMonitor>,
    pub(crate) next_pending_spawn_monitor: usize,
    pub(crate) pending_spawn_replies: Vec<SelectedNodeDownSpawnReply>,
    pub(crate) next_pending_spawn_reply: usize,
    pub(crate) noconnection_result: dreamvm_process::DistSpawnReplyResult,
    pub(crate) spawn_cleanups: Vec<Option<dreamvm_process::DistSpawnCleanupState>>,
    pub(crate) next_spawn_cleanup: usize,
    pub(crate) pending_monitors: Vec<dreamvm_process::PendingDistMonitor>,
    pub(crate) next_pending_monitor: usize,
    pub(crate) pending_channel_monitors: Vec<dreamvm_term::Ref>,
    pub(crate) next_pending_channel_monitor: usize,
    pub(crate) inbound_name_monitors: Vec<(dreamvm_term::Ref, DreamPid)>,
    pub(crate) next_inbound_name_monitor: usize,
    pub(crate) next_route: usize,
    pub(crate) route_end: usize,
    pub(crate) subscribers: Vec<SelectedNodeUpSubscriber>,
    pub(crate) next_subscriber: usize,
    pub(crate) node_monitors: Vec<SelectedNodeMonitorDown>,
    pub(crate) next_node_monitor: usize,
    pub(crate) net_kernel: Option<DreamPid>,
    pub(crate) incident: Option<crate::host_attachment::HostPanic>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PendingSelectedNodeDownFanout {
    pub(crate) fn retain_incident(&mut self, incident: crate::host_attachment::HostPanic) {
        if self.incident.is_none() {
            self.incident = Some(incident);
        } else {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for PendingSelectedNodeDownFanout {
    fn drop(&mut self) {
        while let Some(cleanup) = self.spawn_cleanups.pop().flatten() {
            if let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(cleanup)))
            {
                self.retain_incident(incident);
            }
        }
        if let Some(incident) = self.incident.take() {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

/// BEAM-engine I/O state owned by one scheduler.
///
/// Holds the per-scheduler I/O-facing state: the port table, the dist inbox
/// channel pair, the idle-wake notify, pending noproc wire replies, and the
/// pending halt code. Each scheduler owns its inboxes and port table.
pub struct SchedulerIo {
    /// Port ownership registry.
    ///
    /// Tracks which ports are owned by which process. When a process exits,
    /// `run_one` closes any ports it owns via
    /// `port_table.close_ports_for_owner`. The scheduler holds the
    /// authoritative `PortTable`; callers that need to open ports obtain a
    /// `&mut PortTable` via `Scheduler::port_table_mut()`.
    pub port_table: PortTable,

    /// Dist-to-scheduler event inbox: producer half.
    ///
    /// The dist coordinator clones this sender and pushes [`dreamvm_resources::DistEvent`]s
    /// onto it without touching resident storage. The scheduler drains the
    /// receiver at slot entry via `drain_dist_inbox`. The sender is exposed
    /// via `Scheduler::dist_inbox_sender`; callers clone it to fan out events
    /// from multiple dist threads to the single scheduler consumer.
    pub dist_inbox_tx: DistInboxSender,

    /// Dist-to-scheduler event inbox: consumer half.
    ///
    /// Drained at slot entry by `drain_dist_inbox`, before Store dequeue.
    /// Never blocks (uses `std::mem::take` under the lock).
    pub dist_inbox_rx: DistInboxReceiver,

    /// Every scheduler's distribution inbox, indexed by scheduler home.
    /// Installed only for a multi-scheduler set and used to forward an inbound
    /// event when its target's fixed owner differs from the coordinator's
    /// initial shard choice.
    pub dist_inbox_routes: Option<DistInboxRoutes>,

    /// Exact selected node-up front retained across bounded fan-out passes.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) pending_selected_nodeup: Option<PendingSelectedNodeUpFanout>,

    /// Exact selected busy-dist down-crossing retained across fan-out passes.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) pending_selected_dist_port_resume: Option<PendingSelectedDistPortResume>,

    /// Exact selected node-down front retained across bounded cleanup passes.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) pending_selected_nodedown: Option<PendingSelectedNodeDownFanout>,

    /// Exact socket delivery and drain suffix retained after admission refusal.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) pending_selected_socket_deliveries: Option<PendingSelectedSocketDeliveries>,

    /// Exact selected OS-signal front and current recipient transaction.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) pending_selected_os_signal: Option<PendingSelectedOsSignalFanout>,

    /// Wake signal for the daemon's idle select.
    ///
    /// Callers (specifically the daemon loop) that push events onto the
    /// dist inbox signal this `Notify` so the idle wait unblocks immediately
    /// rather than waiting up to 5 s for the safety-net timeout to fire.
    /// `notify_one` stores a permit, so a push that arrives before the
    /// awaiter arms still wakes it on the next `.notified()` call.
    ///
    /// Exposed via `Scheduler::dist_inbox_notify`. Lives in the scheduler
    /// crate so `dreamvm-resources` stays sans-IO: the registry holds only a
    /// type-erased `Fn()`.
    pub dist_inbox_notify: Arc<tokio::sync::Notify>,

    /// Raw cross-scheduler control and compatibility inbox: producer half.
    ///
    /// A sibling scheduler routing a control to this scheduler holds a clone of
    /// this sender (via [`crate::Scheduler::cross_sched_inbox_sender`]) and
    /// pushes a [`CrossSchedSignal`] onto it. Selected process delivery uses
    /// the separate arrival-notice lane below. The default profile's delivery
    /// compatibility and scheduler controls remain here.
    ///
    /// The sender is held so the receiver outlives every sibling; at N=1 nothing
    /// clones it (no sibling exists) and the inbox is always empty, so the drain
    /// is a no-op and behaviour is byte-identical.
    pub sched_inbox_tx: CrossSchedSender<CrossSchedSignal>,

    /// Raw cross-scheduler control and compatibility inbox: consumer half.
    ///
    /// Drained at slot entry by `drain_scheduler_inbox`, ordered alongside
    /// `drain_dist_inbox` / `drain_host_ops` and before Store dequeue.
    /// Non-blocking: `drain` is a single lock + `std::mem::take`, returning an
    /// empty `Vec` when nothing is queued (every slot at N=1).
    pub sched_inbox_rx: CrossSchedReceiver<CrossSchedSignal>,

    /// Exact-route PID-control lane: producer half.
    ///
    /// Every record retains the route observation which selected its target.
    /// Selected delivery uses its `arrival_inbox_tx`; this lane retains
    /// scheduler controls such as suspend release and autoload readiness. The
    /// default profile also uses it for its payload-free delivery wake.
    pub routed_pid_inbox_tx: CrossSchedSender<RoutedPidSignal>,

    /// Exact-route PID-control lane: single-consumer half.
    pub routed_pid_inbox_rx: CrossSchedReceiver<RoutedPidSignal>,

    /// Selected exact-ingress notice lane: producer half.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub arrival_inbox_tx: CrossSchedSender<ArrivalWakeNotice>,

    /// Selected exact-ingress notice lane: VM-owned consumer half.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub arrival_inbox_rx: CrossSchedReceiver<ArrivalWakeNotice>,

    /// Wake signal for the daemon's idle select when a cross-scheduler signal
    /// arrives. Mirrors `dist_inbox_notify`: a sibling that enqueues onto
    /// `sched_inbox_tx` signals this `Notify` so an idle target scheduler
    /// unblocks and drains. At N=1 nothing signals it.
    pub sched_inbox_notify: Arc<tokio::sync::Notify>,

    /// Allocation-complete selected trace-barrier starts committed only after
    /// the lexical BIF return becomes visible.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) trace_delivered_start_tx: CrossSchedSender<SelectedTraceDeliveredStart>,
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) trace_delivered_start_rx: CrossSchedReceiver<SelectedTraceDeliveredStart>,

    /// Purpose-specific participant lane owned by this physical scheduler.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) trace_delivered_participant_tx:
        CrossSchedSender<SelectedTraceDeliveredParticipant>,
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) trace_delivered_participant_rx:
        CrossSchedReceiver<SelectedTraceDeliveredParticipant>,

    /// Successful or failed barrier completions returned to this origin.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) trace_delivered_completion_tx:
        CrossSchedSender<SelectedTraceDeliveredCompletion>,
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) trace_delivered_completion_rx:
        CrossSchedReceiver<SelectedTraceDeliveredCompletion>,

    /// Every physical scheduler route, including self and offline workers.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) trace_delivered_routes: Arc<[SelectedTraceDeliveredRoute]>,

    /// Tokens claimed before ingress and acknowledged after its complete pass.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) active_trace_delivered_participants:
        Option<OwnedBatchDrain<SelectedTraceDeliveredParticipant>>,

    /// One-shot barriers used only by exact selected scheduler tests.
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    pub(crate) delay_trace_delivered_participant_once: bool,
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    pub(crate) refuse_trace_delivered_allocation_once: bool,
    #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
    pub(crate) trace_delivered_observation: SelectedTraceDeliveredObservation,

    /// Off-scheduler module preparation results, applied at slot boundaries.
    pub(crate) autoload_tx: CrossSchedSender<AutoloadPrepared>,

    /// Single-consumer half of [`Self::autoload_tx`].
    pub(crate) autoload_rx: CrossSchedReceiver<AutoloadPrepared>,

    /// Completion lane for off-thread explicit code-operation preparation.
    pub(crate) code_operation_tx: CrossSchedSender<CodeOperationPrepared>,
    pub(crate) code_operation_rx: CrossSchedReceiver<CodeOperationPrepared>,

    /// Typed classic-inet reader-quiescence completions.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) inet_control_tx: CrossSchedSender<SelectedInetControlQuiesced>,
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) inet_control_rx: CrossSchedReceiver<SelectedInetControlQuiesced>,
    /// Quiescence observed before the post-reader socket-delivery drain.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) pending_inet_control_quiescence: Option<PendingSelectedInetControlQuiescence>,

    /// Wake signal for an idle scheduler when a socket reader task pushes an
    /// active-mode [`dreamvm_resources::socket_delivery::SocketMessage`].
    ///
    /// Mirrors `dist_inbox_notify` / `port_table.data_notify()`: the scheduler
    /// installs a closure poking this `Notify` into the per-VM socket-delivery
    /// registry's waker list (via `Scheduler::register_socket_delivery_waker`).
    /// A reader task (on a tokio reactor thread) that pushes a `SocketMessage`
    /// fires that closure, so a scheduler parked in `park_for_io` / the daemon
    /// idle-select unblocks and drains the delivery within one loop trip rather
    /// than waiting out its bounded re-poll.
    ///
    /// This closes the active-mode delivery wakeup seam: without it, a buffered
    /// socket read landing while the scheduler is idle sits undelivered until the
    /// next re-poll, stalling timing-sensitive `{active, once}` protocols (ssh
    /// handshakes). `notify_one` stores a permit, so a push arriving before the
    /// idle select arms still wakes it on the next `.notified()` call.
    ///
    /// Lives in the scheduler crate so `dreamvm-resources` stays sans-IO: the
    /// registry holds only a type-erased `Fn()`.
    pub socket_delivery_notify: Arc<tokio::sync::Notify>,

    /// Pending `DOP_MONITOR_P_EXIT(noproc)` replies.
    ///
    /// Accumulated by `Scheduler::apply_dist_events` when a
    /// `DistEvent::MonitorP` arrives for a non-existent local pid. OTP
    /// requires an immediate noproc reply so the remote `erlang:monitor/2`
    /// resolves to `{'DOWN', Ref, process, Pid, noproc}` instead of hanging.
    ///
    /// The scheduler cannot write to the wire (it holds no socket handle);
    /// its distribution service drains this queue once per loop iteration via
    /// `Scheduler::take_pending_dist_replies` and routes each entry through
    /// `DreamNode::send_monitor_p_exit_noproc`. Worker services publish the
    /// same batch to the primary connection owner.
    pub pending_dist_replies: Vec<NoprocReply>,

    /// Pending halt code from `init:stop/{0,1}` or `init:reboot/0`.
    ///
    /// Set by the `dispatch_init` intercept (via `ProcessBifCtx::halt_request`)
    /// when a BEAM process calls one of the init shutdown functions. Drained by
    /// `run_one` after each slot into [`SchedulerIo::halt_drain`]; the halt
    /// surfaces as `RunResult::HaltRequested(code)` once the run queue
    /// empties (or the drain's slot budget expires).
    ///
    /// Convention: `>= 0` = exit code; `-1` = reboot requested.
    pub pending_halt: Option<i32>,

    /// Node-termination reason discovered by an out-of-slot exit path.
    ///
    /// Most application-controller exits happen as an interpreter result and
    /// return `RunResult::NodeTerminated` directly. Fatal trap interruption and
    /// abnormal port-exit delivery run in the scheduler's auxiliary drains;
    /// they store the same outcome here so the next dispatch boundary surfaces
    /// it instead of silently keeping the node alive.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub pending_node_termination: Option<OffHeapTerm>,
    /// Selected owner of the same deferred node-termination result.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub pending_node_termination: Option<OwnedTerm>,

    /// Armed halt waiting for the run queue to drain.
    ///
    /// OTP's `init:stop/0` is asynchronous (`init.erl`: `init ! {stop,stop}`,
    /// returns `ok` immediately) and the actual halt sits behind init's
    /// orderly shutdown walk -- many scheduling rounds in which every
    /// already-runnable process gets its slots. The observable consequence:
    /// the shell's synchronous io round-trip after `q().` always completes
    /// (the `ok` echo and next prompt reach the tty) before the VM exits.
    /// Surfacing the halt at the requesting slot's boundary preempted that
    /// io, so the REPL's `q().` printed nothing.
    ///
    /// `slots_left` bounds the drain so a busy-looping process cannot
    /// postpone the halt forever (OTP guarantees the halt via force-kill in
    /// `shutdown_pids`).
    pub halt_drain: Option<HaltDrain>,

    /// Pending apply-result routes (the VM-apply trampoline), keyed on the
    /// transient applier's domain-validated local `(id, serial)`.
    ///
    /// `HostOp::ApplyMfa` (KA-3 file device) and `HostOp::ApplyMfaNative` (the
    /// native-callback-into-BEAM primitive) both spawn a transient process to
    /// evaluate one `catch module:function(args)` and record a route here. When
    /// `run_one` retires the transient (normally or via a raise) it consumes the
    /// matching route and delivers the captured outcome (the return value, or
    /// `{'EXIT', Reason}` on a raise -- OTP `catch`) to the route's sink: a
    /// device pid's mailbox (file device), or a native caller's one-shot channel
    /// (native callback). Under the selected runtime a Device entry retains its
    /// exact owned outcome until destination-owned publication succeeds or the
    /// device is gone. Empty for every scheduler that serves neither, so the
    /// per-exit lookup is a single `is_empty` short-circuit.
    pub apply_result_routes: HashMap<(u32, u32), ApplyResultRoute>,

    /// Head of the selected file-device result retry FIFO.
    ///
    /// Links live in the corresponding [`ApplyResultRoute::Device`] entries,
    /// so retry ordering needs no second allocating container.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) pending_selected_device_apply_head: Option<(u32, u32)>,

    /// Tail of the selected file-device result retry FIFO.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) pending_selected_device_apply_tail: Option<(u32, u32)>,

    /// Head of the selected native-callback result continuation FIFO.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) pending_selected_native_apply_result_head: Option<(u32, u32)>,

    /// Tail of the selected native-callback result continuation FIFO.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) pending_selected_native_apply_result_tail: Option<(u32, u32)>,

    /// One-shot impossible host reserve used by selected Native-result tests.
    #[cfg(all(feature = "term-heap-kernel-migration", test))]
    pub(crate) selected_native_apply_capacity_fault: bool,

    /// One-shot publication refusal used by the selected Device tests.
    #[cfg(all(feature = "term-heap-kernel-migration", test))]
    pub(crate) selected_device_apply_publication_fault: Option<SelectedDeviceApplyPublicationFault>,

    /// One-shot senders a native caller deposited while awaiting a
    /// `HostOp::ApplyMfaNative`, keyed on the request `token`.
    ///
    /// The [`NativeCallbackHandle`](crate::NativeCallbackHandle) inserts a
    /// sender here BEFORE pushing the `ApplyMfaNative` op; the drain pops it back
    /// out (a one-shot sender cannot ride the `Clone + Eq` `HostOp` wire enum, so
    /// `token` is the indirection) and moves it into an
    /// `ApplyResultRoute::Native`. Shared `Arc` so the handle (which may run on
    /// any tokio thread) and the scheduler thread both reach it. Empty for every
    /// scheduler with no native-callback consumer.
    pub native_apply_pending: NativeApplyPending,

    /// Shared monotonic token counter for the native-callback handles this
    /// scheduler hands out. Every `Scheduler::native_callback_handle` clone --
    /// the epmd consumer, an `erl_tracer`, the per-slot `sni_fun` handle --
    /// shares this one `Arc` so their tokens never collide in the single
    /// [`SchedulerIo::native_apply_pending`] map. Threaded into
    /// [`NativeCallbackHandle::new`](dreamvm_node_substrate::NativeCallbackHandle::new).
    pub native_apply_token: Arc<std::sync::atomic::AtomicU64>,

    /// Selected fun callback retained before the next HostOp may overtake it.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) pending_selected_native_apply_fun: Option<PendingSelectedNativeApplyFun>,

    /// Selected MFA input retained before the next HostOp may overtake it.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) pending_selected_apply_mfa: Option<PendingSelectedApplyMfa>,

    /// One-shot source-capacity refusal for selected MFA continuation tests.
    #[cfg(all(feature = "term-heap-kernel-migration", test))]
    pub(crate) selected_apply_mfa_capacity_fault: bool,

    /// The transient runner pid backing each in-flight eval, keyed by its
    /// channel-alias ref, so
    /// [`HostOp::CancelChannelAlias`](dreamvm_node_substrate::HostOp::CancelChannelAlias) can
    /// kill the runner by alias (`exit(runner, kill)`). Populated when the eval
    /// runner is spawned, cleared on the runner's exit or on cancel. Every entry
    /// has a matching `ApplyResultRoute::EvalAlias` keyed by the same runner;
    /// that route pins the runner to its owner, so the runner and both
    /// scheduler-local registries cannot be separated. Empty for every scheduler with no
    /// in-flight eval.
    pub eval_runners: HashMap<Vec<u32>, DreamPid>,

    /// Monotonic local identity source for scheduler-owned operations parked
    /// on the VM-wide autoload transaction.
    pub(crate) next_module_load_intent: u64,

    /// Exact host-apply and pending-spawn operations parked while their target
    /// module loads. VM-wide coordination retains only the opaque key.
    pub(crate) module_load_intents: HashMap<ModuleLoadIntentId, PendingModuleLoadOperation>,

    /// Direct index from a Store-owned pending spawn to its parked operation.
    pub(crate) spawn_module_load_intents: HashMap<(u32, u32), ModuleLoadIntentId>,
}

/// A one-shot route recorded when a transient applier is spawned: on the
/// applier's exit, its outcome (return value, or `{'EXIT', Reason}` on a raise)
/// is delivered to the route's sink.
pub enum ApplyResultRoute {
    /// KA-3 file-device `get_until`: deliver `{'$file_io_apply_result', token,
    /// Result}` into `device_pid`'s mailbox; the `FileDeviceDriver` picks it up
    /// next slot and resumes the suspended device loop.
    Device {
        /// The device pid awaiting the apply-result.
        device_pid: DreamPid,
        /// The `get_until` token correlating the result to the suspended request.
        token: u64,
        /// Exact selected result retained until destination-owned publication.
        #[cfg(feature = "term-heap-kernel-migration")]
        pending: Option<SelectedDeviceApplyOutcome>,
        /// Next retained Device result in scheduler-local FIFO order.
        #[cfg(feature = "term-heap-kernel-migration")]
        pending_next: Option<(u32, u32)>,
    },
    /// Native-callback-into-BEAM: ETF-encode the outcome and send it down the
    /// native caller's one-shot channel. The caller `await`s the receiver off
    /// the scheduler thread.
    Native {
        /// The one-shot sender the native caller awaits.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        reply: dreamvm_node_substrate::NativeCallbackSender,
        /// Bounded selected result state and exact reply ownership.
        #[cfg(feature = "term-heap-kernel-migration")]
        pending: SelectedNativeApplyResult,
    },
    /// Fiber `global` / `via` destination resolution. The transient applier
    /// runs the registry's `whereis_name/1`; this payload retains the original
    /// operation until its pid result is available.
    FiberResolver(Box<FiberResolverPayload>),
    /// Crash-isolated MFA evaluation requested by a scheduler fiber.
    FiberEval {
        /// The fiber whose parked coroutine receives the outcome.
        fiber: DreamPid,
    },
    /// Custom `erl_tracer` module `enabled/3` stage: this route is the outcome
    /// of a `Module:enabled(Tag, State, Tracee)` transient applier. When it
    /// returns the atom `trace`, the scheduler spawns the follow-on
    /// `Module:trace(Tag, State, Tracee, TraceTerm, Opts)` applier; `discard`
    /// (or any non-atom / raised outcome) drops the event; `remove` untraces the
    /// tracee. The follow-on payload is detached once into VM-owned
    /// [`dreamvm_term::OffHeapTerm`] values because the enabled applier resolves
    /// on a later slot.
    ModuleTraceEnabled(Box<ModuleTracePayload>),
    /// A transient applier whose outcome is intentionally ignored: the
    /// `erl_tracer` `trace/5` callback returns `ok`, which OTP discards.
    Discard,
    /// Off-VM `eval`
    /// ([`HostOp::Eval`](dreamvm_node_substrate::HostOp::Eval)): route the
    /// runner's tagged return or raised-exception outcome through the channel
    /// alias `alias` to the waiting off-VM caller. Delivering it takes (and
    /// thereby unregisters) the channel alias, so a late reply after a cancel
    /// drops silently. `alias` also keys the [`SchedulerIo::eval_runners`]
    /// bookkeeping cleared here.
    EvalAlias {
        /// The channel-alias ref the reply routes through AND the eval was keyed
        /// by (`{Ref, Outcome}`'s `Ref`, and the `eval_runners` key).
        alias: DreamRef,
    },
}

/// Catch shape retained while one selected native result is encoded.
#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SelectedNativeApplyResultKind {
    Return,
    CaughtExit,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedNativeApplyResultKind {
    pub(crate) fn public(self) -> dreamvm_node_substrate::SelectedNativeApplyOutcome {
        match self {
            Self::Return => dreamvm_node_substrate::SelectedNativeApplyOutcome::Return,
            Self::CaughtExit => dreamvm_node_substrate::SelectedNativeApplyOutcome::CaughtExit,
        }
    }
}

/// One exact bounded stage in a selected native callback result.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum SelectedNativeApplyResultState {
    Awaiting,
    Encoding {
        kind: SelectedNativeApplyResultKind,
        session: dreamvm_etf::SelectedOwnedEtfEncodeSession,
    },
}

/// Contained owner for one selected native callback result continuation.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct SelectedNativeApplyResult {
    pub(crate) reply: Option<dreamvm_node_substrate::NativeCallbackSender>,
    pub(crate) state: Option<SelectedNativeApplyResultState>,
    pub(crate) pending_next: Option<(u32, u32)>,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedNativeApplyResult {
    pub(crate) fn awaiting(reply: dreamvm_node_substrate::NativeCallbackSender) -> Self {
        Self {
            reply: Some(reply),
            state: Some(SelectedNativeApplyResultState::Awaiting),
            pending_next: None,
        }
    }

    pub(crate) fn is_awaiting(&self) -> bool {
        matches!(self.state, Some(SelectedNativeApplyResultState::Awaiting))
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for SelectedNativeApplyResult {
    fn drop(&mut self) {
        if let Some(state) = self.state.take()
            && let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(state)))
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

/// One selected file-device tokenizer result retained across publication retry.
///
/// The source remains an immutable owner outside every resident heap. Each
/// attempt shares one role into the destination transaction, which either
/// publishes before wake or leaves this exact source installed for retry.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) struct SelectedDeviceApplyOutcome {
    result: Option<OwnedTerm>,
    raised: bool,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SelectedDeviceApplyOutcome {
    pub(crate) fn returned(result: OwnedTerm) -> Self {
        Self {
            result: Some(result),
            raised: false,
        }
    }

    pub(crate) fn raised(caught_reason: OwnedTerm) -> Self {
        Self {
            result: Some(caught_reason),
            raised: true,
        }
    }

    pub(crate) fn result(&self) -> &OwnedTerm {
        self.result
            .as_ref()
            .expect("a pending device result retains its exact source")
    }

    pub(crate) const fn is_raised(&self) -> bool {
        self.raised
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Drop for SelectedDeviceApplyOutcome {
    fn drop(&mut self) {
        let Some(result) = self.result.take() else {
            return;
        };
        if let Err(incident) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(result)))
        {
            crate::host_attachment::retire_panic_contained(incident);
        }
    }
}

/// One-shot selected Device publication failure injected after preparation.
#[cfg(all(feature = "term-heap-kernel-migration", test))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SelectedDeviceApplyPublicationFault {
    /// Refuse root scratch inside the destination-owned install transaction.
    RootScratch,
    /// Model a structural preparation or installation failure.
    Structural,
    /// Report an incident after mailbox publication but before wake commit.
    Postcommit,
}

/// One scheduler-owned operation whose exact continuation waits for module
/// autoload. Terms are detached because the operation can span process slots.
pub(crate) enum PendingModuleLoadOperation {
    HostApply(PendingHostApply),
    SpawnIntent {
        pid: DreamPid,
        module: dreamvm_term::AtomIndex,
        completion: Option<AutoloadCompletion>,
    },
}

pub(crate) enum PendingHostApply {
    Mfa {
        module: erly_symbols::Atom,
        function: erly_symbols::Atom,
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        args: Vec<OffHeapTerm>,
        #[cfg(feature = "term-heap-kernel-migration")]
        args: Vec<dreamvm_term::OwnedTerm>,
        route: ApplyResultRoute,
    },
    Fun {
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fun: OffHeapTerm,
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        args: Vec<OffHeapTerm>,
        #[cfg(feature = "term-heap-kernel-migration")]
        target: SelectedNativeApplyFunTarget,
        #[cfg(feature = "term-heap-kernel-migration")]
        values: Vec<OwnedTerm>,
        route: ApplyResultRoute,
    },
}

/// A fiber operation waiting for a BEAM destination resolver callback.
pub struct FiberResolverPayload {
    /// The fiber whose trap must be resumed.
    pub fiber: DreamPid,
    /// The send or call to continue after resolution.
    pub operation: FiberResolvedOperation,
}

/// Continuation carried across a fiber's `whereis_name/1` callback.
pub enum FiberResolvedOperation {
    /// Route one fire-and-forget message to the resolved pid.
    Send {
        /// Detached message retained across callback slots.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        msg: dreamvm_term::OffHeapTerm,
        /// Canonical message owner retained across selected callback slots.
        #[cfg(feature = "term-heap-kernel-migration")]
        msg: dreamvm_term::OwnedTerm,
    },
    /// Start the existing monitored gen_call path against the resolved pid.
    Call {
        /// Detached request retained across callback slots.
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        req: dreamvm_term::OffHeapTerm,
        /// Canonical request owner retained across selected callback slots.
        #[cfg(feature = "term-heap-kernel-migration")]
        req: dreamvm_term::OwnedTerm,
        /// Relative reply timeout, started when the resolver completes.
        deadline_ms: Option<u64>,
    },
}

/// The follow-on payload carried by [`ApplyResultRoute::ModuleTraceEnabled`]:
/// everything needed to spawn `Module:trace/5` once `enabled/3` returns
/// `trace`. Terms are detached so the payload is `Send`, preserves exact VM
/// provenance and opaque resources, and survives the slots between the enabled
/// spawn and its resolution.
pub struct ModuleTracePayload {
    /// The tracer module (implements `enabled/3` + `trace/5`).
    pub module: erly_symbols::Atom,
    /// The traced process, needed to honor an `enabled/3` -> `remove` verdict.
    pub tracee: DreamPid,
    /// `TracerState` (`argv[1]`).
    pub state: dreamvm_term::OffHeapTerm,
    /// Trace tag (`argv[0]`).
    pub tag: dreamvm_term::OffHeapTerm,
    /// `TraceTerm` (`argv[3]` of `trace/5`).
    pub term: dreamvm_term::OffHeapTerm,
    /// `Opts` map (`argv[4]` of `trace/5`).
    pub opts: dreamvm_term::OffHeapTerm,
}

/// An `init:stop`-requested halt draining toward quiescence.
#[derive(Debug, Clone, Copy)]
pub struct HaltDrain {
    /// The halt code (`>= 0` = exit code; `-1` = reboot requested).
    pub code: i32,
    /// Remaining slot budget before the halt surfaces unconditionally.
    pub slots_left: u32,
}

impl SchedulerIo {
    /// Construct scheduler I/O with fresh channels, empty queues, and the VM's
    /// shared port-ID sequence.
    pub fn new(
        io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
        environment: Arc<dreamvm_resources::env_store::EnvStore>,
        port_id_generator: PortIdGenerator,
        identity_domain: VmIdentityDomain,
    ) -> Self {
        let (dist_inbox_tx, dist_inbox_rx) = DistInbox::new_in_domain(identity_domain.clone());
        let (sched_inbox_tx, sched_inbox_rx) = Channel::<CrossSchedSignal>::new();
        let (routed_pid_inbox_tx, routed_pid_inbox_rx) = Channel::<RoutedPidSignal>::new();
        #[cfg(feature = "term-heap-kernel-migration")]
        let (arrival_inbox_tx, arrival_inbox_rx) = Channel::<ArrivalWakeNotice>::new();
        #[cfg(feature = "term-heap-kernel-migration")]
        let (trace_delivered_start_tx, trace_delivered_start_rx) =
            Channel::<SelectedTraceDeliveredStart>::new();
        #[cfg(feature = "term-heap-kernel-migration")]
        let (trace_delivered_participant_tx, trace_delivered_participant_rx) =
            Channel::<SelectedTraceDeliveredParticipant>::new();
        #[cfg(feature = "term-heap-kernel-migration")]
        let (trace_delivered_completion_tx, trace_delivered_completion_rx) =
            Channel::<SelectedTraceDeliveredCompletion>::new();
        let sched_inbox_notify = Arc::new(tokio::sync::Notify::new());
        #[cfg(feature = "term-heap-kernel-migration")]
        let trace_delivered_routes = Arc::from([SelectedTraceDeliveredRoute {
            sender: trace_delivered_participant_tx.clone(),
            notify: Arc::clone(&sched_inbox_notify),
        }]);
        let (autoload_tx, autoload_rx) = Channel::<AutoloadPrepared>::new();
        let (code_operation_tx, code_operation_rx) = Channel::<CodeOperationPrepared>::new();
        #[cfg(feature = "term-heap-kernel-migration")]
        let (inet_control_tx, inet_control_rx) = Channel::<SelectedInetControlQuiesced>::new();
        Self {
            port_table: PortTable::with_vm_resources_and_id_generator(
                io_accounting,
                environment,
                port_id_generator,
                identity_domain,
            ),
            dist_inbox_tx,
            dist_inbox_rx,
            dist_inbox_routes: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_selected_nodeup: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_selected_dist_port_resume: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_selected_nodedown: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_selected_socket_deliveries: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_selected_os_signal: None,
            dist_inbox_notify: Arc::new(tokio::sync::Notify::new()),
            sched_inbox_tx,
            sched_inbox_rx,
            routed_pid_inbox_tx,
            routed_pid_inbox_rx,
            #[cfg(feature = "term-heap-kernel-migration")]
            arrival_inbox_tx,
            #[cfg(feature = "term-heap-kernel-migration")]
            arrival_inbox_rx,
            sched_inbox_notify,
            #[cfg(feature = "term-heap-kernel-migration")]
            trace_delivered_start_tx,
            #[cfg(feature = "term-heap-kernel-migration")]
            trace_delivered_start_rx,
            #[cfg(feature = "term-heap-kernel-migration")]
            trace_delivered_participant_tx,
            #[cfg(feature = "term-heap-kernel-migration")]
            trace_delivered_participant_rx,
            #[cfg(feature = "term-heap-kernel-migration")]
            trace_delivered_completion_tx,
            #[cfg(feature = "term-heap-kernel-migration")]
            trace_delivered_completion_rx,
            #[cfg(feature = "term-heap-kernel-migration")]
            trace_delivered_routes,
            #[cfg(feature = "term-heap-kernel-migration")]
            active_trace_delivered_participants: None,
            #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
            delay_trace_delivered_participant_once: false,
            #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
            refuse_trace_delivered_allocation_once: false,
            #[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
            trace_delivered_observation: SelectedTraceDeliveredObservation::default(),
            autoload_tx,
            autoload_rx,
            code_operation_tx,
            code_operation_rx,
            #[cfg(feature = "term-heap-kernel-migration")]
            inet_control_tx,
            #[cfg(feature = "term-heap-kernel-migration")]
            inet_control_rx,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_inet_control_quiescence: None,
            socket_delivery_notify: Arc::new(tokio::sync::Notify::new()),
            pending_dist_replies: Vec::new(),
            pending_halt: None,
            pending_node_termination: None,
            halt_drain: None,
            apply_result_routes: HashMap::new(),
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_selected_device_apply_head: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_selected_device_apply_tail: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_selected_native_apply_result_head: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_selected_native_apply_result_tail: None,
            #[cfg(all(feature = "term-heap-kernel-migration", test))]
            selected_native_apply_capacity_fault: false,
            #[cfg(all(feature = "term-heap-kernel-migration", test))]
            selected_device_apply_publication_fault: None,
            native_apply_pending: Arc::new(std::sync::Mutex::new(HashMap::new())),
            native_apply_token: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_selected_native_apply_fun: None,
            #[cfg(feature = "term-heap-kernel-migration")]
            pending_selected_apply_mfa: None,
            #[cfg(all(feature = "term-heap-kernel-migration", test))]
            selected_apply_mfa_capacity_fault: false,
            eval_runners: HashMap::new(),
            next_module_load_intent: 1,
            module_load_intents: HashMap::new(),
            spawn_module_load_intents: HashMap::new(),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn trace_delivered_participant_sender(
        &self,
    ) -> CrossSchedSender<SelectedTraceDeliveredParticipant> {
        self.trace_delivered_participant_tx.clone()
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn install_trace_delivered_routes(
        &mut self,
        routes: Arc<[SelectedTraceDeliveredRoute]>,
    ) {
        assert!(!routes.is_empty(), "a scheduler set has a physical worker");
        self.trace_delivered_routes = routes;
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn commit_trace_delivered_start(
        &self,
        batch: SelectedTraceDeliveredStartBatch,
    ) {
        let _ = self.trace_delivered_start_tx.commit_prepared(batch);
        self.sched_inbox_notify.notify_one();
    }

    /// Admit at most one physical participant per pass. Allocation refusal
    /// restores the exact start, and each admitted participant advances that
    /// start's route cursor before the receiver advances to another start.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn drive_trace_delivered_fanout(&mut self) {
        let Some(mut start) = self.trace_delivered_start_rx.take_front() else {
            return;
        };

        if start.barrier.is_none() {
            #[cfg(feature = "test-observability")]
            if std::mem::take(&mut self.refuse_trace_delivered_allocation_once) {
                self.trace_delivered_observation.allocation_retries += 1;
                self.trace_delivered_start_rx.restore_front(start);
                return;
            }
            let mut completion = match PreparedOwnedBatch::try_with_capacity(1) {
                Ok(completion) => completion,
                Err(_) => {
                    self.trace_delivered_start_rx.restore_front(start);
                    return;
                }
            };
            let request = start
                .request
                .take()
                .expect("an unarmed trace barrier retains its semantic request");
            let (caller, target, reference) = request.into_parts();
            let result = Arc::new(SelectedTraceDeliveredResult {
                failed: AtomicBool::new(false),
                caller,
                target,
                reference,
            });
            completion.push_prepared(SelectedTraceDeliveredCompletion {
                state: Some(SelectedTraceDeliveredMarkerState::Pending(Arc::clone(
                    &result,
                ))),
            });
            start.barrier = Some(Arc::new(SelectedTraceDeliveredBarrier {
                remaining: AtomicUsize::new(self.trace_delivered_routes.len()),
                result,
                completion_tx: self.trace_delivered_completion_tx.clone(),
                completion_notify: Arc::clone(&self.sched_inbox_notify),
                completion: Mutex::new(Some(completion)),
            }));
            #[cfg(feature = "test-observability")]
            {
                self.trace_delivered_observation.barriers_armed += 1;
            }
        }

        #[cfg(feature = "test-observability")]
        if std::mem::take(&mut self.refuse_trace_delivered_allocation_once) {
            self.trace_delivered_observation.allocation_retries += 1;
            self.trace_delivered_start_rx.restore_front(start);
            return;
        }
        let mut token = match PreparedOwnedBatch::try_with_capacity(1) {
            Ok(token) => token,
            Err(_) => {
                self.trace_delivered_start_rx.restore_front(start);
                return;
            }
        };
        let route = self
            .trace_delivered_routes
            .get(start.next_route)
            .expect("one trace barrier cursor stays inside the physical route census");
        token.push_prepared(SelectedTraceDeliveredParticipant {
            barrier: start.barrier.as_ref().map(Arc::clone),
        });
        start.next_route += 1;
        if route.sender.commit_prepared(token).is_ok() {
            #[cfg(feature = "test-observability")]
            {
                self.trace_delivered_observation.participants_admitted += 1;
            }
            route.notify.notify_one();
        }
        if start.next_route < self.trace_delivered_routes.len() {
            self.trace_delivered_start_rx.restore_front(start);
        }
    }

    /// Claim participant tokens before any ingress producer runs this pass.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn begin_trace_delivered_ingress_pass(&mut self) {
        if self.active_trace_delivered_participants.is_none() {
            self.active_trace_delivered_participants =
                Some(self.trace_delivered_participant_rx.drain_owned());
        }
    }

    /// Acknowledge only tokens which observed the complete current ingress
    /// pass. Tokens arriving after the begin hook remain queued for a later
    /// slot and can never acknowledge inline with their origin BIF.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn finish_trace_delivered_ingress_pass(&mut self) {
        let Some(participants) = self.active_trace_delivered_participants.as_ref() else {
            return;
        };
        #[cfg(feature = "test-observability")]
        if !participants.is_empty()
            && std::mem::take(&mut self.delay_trace_delivered_participant_once)
        {
            return;
        }
        let participants = self
            .active_trace_delivered_participants
            .take()
            .expect("the active trace participant batch was observed");
        for participant in participants {
            #[cfg(feature = "test-observability")]
            {
                self.trace_delivered_observation.participants_acknowledged += 1;
            }
            participant.acknowledge();
        }
    }
}
