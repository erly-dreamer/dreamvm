//! The scheduler side of the scheduler-to-node distribution bridge.
//!
//! A BEAM process that sends, links, monitors, unlinks, exits, or spawns
//! across a node boundary cannot reach a peer connection: the BIF holds
//! resident authority, and the connections belong to the node driver. So each
//! such operation parks a typed record on one of this scheduler's outbound
//! distribution queues, and the driver claims them at its next turn.
//!
//! [`DistOutbox`] is that claim surface.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::PendingDistSend;
use dreamvm_process::{
    PendingDistDemonitor, PendingDistExit, PendingDistLink, PendingDistLinkExitDrain,
    PendingDistMonitor, PendingDistNameMonitorBind, PendingDistRelationshipNoproc,
    PendingDistSpawnLink, PendingDistSpawnMonitor, PendingDistSpawnReply, PendingDistSpawnRequest,
    PendingDistUnlink, PendingOffVmRemoteChannelDemonitor, PendingOffVmRemoteChannelMonitor,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_process::{
    PendingOwnedDistSend, PreparedOwnedDistSendAdmission, ResidentOwnedSendPayload,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedTerm;
use dreamvm_term::Ref as DreamRef;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;

use crate::ProcessKernel;

/// One scheduler's outbound distribution work, as a node driver claims it.
///
/// Obtained from [`Scheduler::dist_outbox`](crate::Scheduler::dist_outbox) and
/// held only for the claim. Each `take_*` empties one category and hands the
/// records to the caller, which then owns them: a claimed batch that is never
/// routed is a batch of dropped signals.
///
/// # Why the categories are claimed separately
///
/// A single "take the whole outbox" call would be a smaller surface, and it
/// does not fit either consumer.
///
/// - **The two consumers claim different subsets in different orders.** The
///   single-scheduler driver claims all fifteen categories in wire order --
///   "a link must reach the wire before a same-batch send or RPC reply" -- and
///   interleaves the off-VM channel steps between them. The multi-worker
///   runtime publishes twelve of them to its coordinator, in another order,
///   and never claims the registered-name monitor binds or either off-VM
///   channel category. A whole-outbox claim would have to pick one order and
///   would start draining categories the worker path does not route.
/// - **The worker path stops mid-claim.** It publishes each category onto a
///   bounded channel and abandons the rest of the turn when that channel is
///   full, leaving the unclaimed categories parked for the next turn. A
///   whole-outbox claim moves every category out first, so the unpublished
///   remainder would need putting back -- a second copy of the queue outside
///   the owner that holds it.
/// - **The claim is not cancellation-safe**, and the window is per category.
///   A driver turn awaits the transport between claims; a dropped future loses
///   what it had already claimed. Claiming everything up front widens that
///   loss from one category to fifteen.
///
/// So the outbox is one seam with one entry point, and the categories inside
/// it stay separable because the routing genuinely is.
///
/// # Post-cut shape
///
/// Every method here is a `ProcessState` operation. The outbound queues, the
/// alias table, and the established-channel-monitor map are all
/// resident-independent state, so this whole surface remains on the kernel's
/// `ProcessState` half while residents live in `ResidentStore`. The two
/// distribution operations that do read residents, process liveness and the
/// `{nodedown, Node}` fan-out -- are deliberately not on this type; they are
/// scheduler methods, because they need a resident visit and this does not.
pub struct DistOutbox<'sched> {
    pub(crate) kernel: &'sched mut ProcessKernel,
}

impl DistOutbox<'_> {
    /// Whether a link or unlink is waiting for the node driver.
    ///
    /// The daemon uses this read-only hint to end a long scheduler batch as
    /// soon as relationship work is parked. The later claim still owns the
    /// records and their wire order.
    pub fn has_pending_relationship_work(&self) -> bool {
        !self.kernel.state().pending_dist_links().is_empty()
            || !self.kernel.state().pending_dist_unlinks().is_empty()
    }

    /// Claim outbound sends parked by `erlang:send/2,3`, the `!` operator, a
    /// native host's `HostOp::Send`, and alias replies.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn take_sends(&mut self) -> Vec<PendingDistSend> {
        self.kernel.state_mut().take_pending_dist_sends()
    }

    /// Claim selected canonical owned distribution sends.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn take_sends(&mut self) -> Vec<PendingOwnedDistSend> {
        self.kernel.state_mut().take_pending_owned_dist_sends()
    }

    /// Claim monitor requests parked by `erlang:monitor/2,3` against a remote
    /// target.
    pub fn take_monitors(&mut self) -> Vec<PendingDistMonitor> {
        self.kernel.state_mut().take_pending_dist_monitors()
    }

    /// Claim demonitor requests parked by `erlang:demonitor/1,2`.
    pub fn take_demonitors(&mut self) -> Vec<PendingDistDemonitor> {
        self.kernel.state_mut().take_pending_dist_demonitors()
    }

    /// Claim link setups parked by `erlang:link/1` against a remote target.
    pub fn take_links(&mut self) -> Vec<PendingDistLink> {
        self.kernel.state_mut().take_pending_dist_links()
    }

    /// Claim link teardowns parked by `erlang:unlink/1`.
    pub fn take_unlinks(&mut self) -> Vec<PendingDistUnlink> {
        self.kernel.state_mut().take_pending_dist_unlinks()
    }

    /// Claim identity-only remote group-leader controls.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn take_group_leaders(&mut self) -> Vec<dreamvm_process::PendingDistGroupLeader> {
        self.kernel.state_mut().take_pending_dist_group_leaders()
    }

    /// Claim exit signals parked by `erlang:exit/2` against a remote target.
    pub fn take_exits(&mut self) -> Vec<PendingDistExit> {
        self.kernel.state_mut().take_pending_dist_exits()
    }

    /// Claim the reverse link-death signals a local exit owes its remote
    /// linkers.
    pub fn take_link_exits(&mut self) -> PendingDistLinkExitDrain {
        self.kernel.state_mut().take_pending_dist_link_exits()
    }

    /// Restore one unattempted reverse link-exit claim after preflight refusal.
    ///
    /// This succeeds only while no later producer has published into the
    /// emptied queue. The scheduler drive calls it in the same exclusive turn
    /// as the claim, before allowing another process slice to run.
    #[doc(hidden)]
    pub fn restore_link_exits(
        &mut self,
        pending: PendingDistLinkExitDrain,
    ) -> Result<(), PendingDistLinkExitDrain> {
        self.kernel
            .state_mut()
            .restore_pending_dist_link_exits(pending)
    }

    /// Claim the exact `noproc` responses an inbound relationship request owes
    /// before the ordinary local-exit fan-out.
    pub fn take_relationship_noprocs(&mut self) -> Vec<PendingDistRelationshipNoproc> {
        self.kernel
            .state_mut()
            .take_pending_dist_relationship_noprocs()
    }

    /// Claim distributed-spawn requests parked by
    /// `erts_internal:dist_spawn_request/4`.
    pub fn take_spawn_requests(&mut self) -> Vec<PendingDistSpawnRequest> {
        self.kernel.state_mut().take_pending_dist_spawn_requests()
    }

    /// Claim the replies this scheduler owes peers whose inbound spawn
    /// requests it handled.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn take_spawn_replies(&mut self) -> Vec<PendingDistSpawnReply> {
        self.kernel
            .state_mut()
            .take_pending_dist_spawn_req_replies()
    }

    /// Claim the selected reply FIFO without copying or rebuilding its entries.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn take_spawn_replies(
        &mut self,
    ) -> dreamvm_resources::OwnedBatchDrain<PendingDistSpawnReply> {
        self.kernel
            .state_mut()
            .take_pending_dist_spawn_req_replies()
    }

    /// Claim successful distributed-spawn link outcomes awaiting connection
    /// bookkeeping or abandoned-link cleanup.
    pub fn take_spawn_links(&mut self) -> Vec<PendingDistSpawnLink> {
        self.kernel.state_mut().take_pending_dist_spawn_links()
    }

    /// Claim successful distributed-spawn monitors awaiting the connection
    /// record that node-down teardown reads.
    pub fn take_spawn_monitors(&mut self) -> Vec<PendingDistSpawnMonitor> {
        self.kernel.state_mut().take_pending_dist_spawn_monitors()
    }

    /// Claim resolved inbound registered-name monitor bindings.
    ///
    /// The scheduler resolved the name to a pid; the driver still owes the
    /// connection table the entry that local-exit fan-out consults.
    pub fn take_name_monitor_binds(&mut self) -> Vec<PendingDistNameMonitorBind> {
        self.kernel
            .state_mut()
            .take_pending_dist_name_monitor_binds()
    }

    /// Claim off-VM channel monitors awaiting establishment on a connection.
    pub fn take_off_vm_channel_monitors(&mut self) -> Vec<PendingOffVmRemoteChannelMonitor> {
        self.kernel
            .state_mut()
            .take_pending_off_vm_remote_channel_monitors()
    }

    /// Claim established channel monitors whose alias was consumed locally and
    /// whose connection entry is now stale.
    pub fn take_off_vm_channel_demonitors(&mut self) -> Vec<PendingOffVmRemoteChannelDemonitor> {
        self.kernel
            .state_mut()
            .take_pending_off_vm_remote_channel_demonitors()
    }

    /// Record that a claimed off-VM channel monitor reached its connection.
    ///
    /// Returns `false` for a reference that does not belong to this VM's
    /// identity domain.
    pub fn establish_off_vm_channel_monitor(
        &mut self,
        monitor: &PendingOffVmRemoteChannelMonitor,
    ) -> bool {
        self.kernel
            .state_mut()
            .establish_off_vm_remote_channel_monitor(monitor)
    }

    /// Forget an established off-VM channel monitor after its request send
    /// failed.
    pub fn forget_off_vm_channel_monitor(&mut self, alias: &DreamRef) {
        self.kernel
            .state_mut()
            .forget_established_off_vm_remote_channel_monitor(alias);
    }

    /// Commit one selected off-VM request after its remote monitor is live.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn commit_off_vm_channel_call(
        &mut self,
        admission: PreparedOwnedDistSendAdmission,
        payload: ResidentOwnedSendPayload,
    ) {
        self.kernel
            .state_mut()
            .commit_owned_dist_send(admission, payload);
    }

    /// Complete an off-VM channel call whose server is gone, retiring the
    /// alias and any monitor state that named it.
    ///
    /// Returns whether a live channel was completed.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    pub fn complete_channel_alias_server_down(&mut self, alias: &DreamRef, reason: Term) -> bool {
        self.kernel
            .state_mut()
            .complete_channel_alias_server_down(alias, reason)
    }

    /// Complete one selected channel call with an owned server-down reason.
    #[cfg(feature = "term-heap-kernel-migration")]
    pub fn complete_channel_alias_server_down_owned(
        &mut self,
        alias: &DreamRef,
        reason: OwnedTerm,
    ) -> bool {
        self.kernel
            .state_mut()
            .complete_channel_alias_server_down_owned(alias, reason)
    }
}
