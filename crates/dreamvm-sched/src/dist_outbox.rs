//! The scheduler side of the scheduler-to-node distribution bridge.
//!
//! A BEAM process that sends, links, monitors, unlinks, exits, or spawns
//! across a node boundary cannot reach a peer connection: the BIF holds
//! resident authority, and the connections belong to the node driver. So each
//! such operation parks a typed record on one of this scheduler's outbound
//! distribution queues, and the driver claims them at its next turn.
//!
//! [`DistOutbox`] is that claim surface.

use dreamvm_process::{
    DistOutboxClaim, PendingDistDemonitor, PendingDistExit, PendingDistLink, PendingDistMonitor,
    PendingDistNameMonitorBind, PendingDistRelationshipNoproc, PendingDistSpawnLink,
    PendingDistSpawnReply, PendingDistSpawnRequest, PendingDistUnlink, PendingOffVmRemoteChannelDemonitor,
    PendingOffVmRemoteChannelMonitor, PreparedOwnedDistSendAdmission, ResidentOwnedSendPayload,
    Stamped,
};

use dreamvm_process::PendingOwnedDistSend;

use dreamvm_term::OwnedTerm;
use dreamvm_term::Ref as DreamRef;

use crate::ProcessKernel;

/// Publishes a scheduler's pending [`dreamvm_process::DistOutboxClaim`] to the
/// node distribution ingress before an owner transfer or scheduler-offline
/// acknowledgement can expose the process on another scheduler.
pub trait DistOutboxPublisher: Send {
    /// Drains and publishes `state`'s pending distribution outbox, returning
    /// `true` once `state` has no unpublished outbound distribution signals.
    fn publish_dist_outbox(&mut self, state: &mut dreamvm_process::ProcessState) -> bool;
}

/// One scheduler's outbound distribution work, as a node driver claims it.
///
/// Obtained from [`Scheduler::dist_outbox`](crate::Scheduler::dist_outbox) and
/// held only for the claim. [`Self::claim`] empties every category at once and
/// hands the records to the caller as one [`DistOutboxClaim`], already merged
/// into the order this scheduler's processes produced them. The caller then
/// owns them: a claimed batch that is never routed is a batch of dropped
/// signals, so the node driver parks the claim on itself before its first
/// await rather than holding it across one.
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

    /// Claim every parked outbound signal, merged into production order.
    pub fn claim(&mut self) -> DistOutboxClaim<PendingOwnedDistSend, PendingDistSpawnLink> {
        self.kernel.state_mut().take_dist_outbox()
    }

    /// Withdraw the unstarted distributed-spawn requests, leaving every other
    /// parked signal where it was.
    ///
    /// A node stop fails these requests with `noconnection` instead of leaving
    /// their requesters waiting for a reply that will never come.
    pub fn take_spawn_requests(&mut self) -> Vec<PendingDistSpawnRequest> {
        self.kernel.state_mut().take_pending_dist_spawn_requests()
    }

    /// Claim one category and park the rest again.
    ///
    /// Test support: it ignores production order on purpose, so a test can
    /// inspect one kind of parked signal without consuming the others.
    fn take_category<T>(
        &mut self,
        take: impl FnOnce(
            &mut DistOutboxClaim<PendingOwnedDistSend, PendingDistSpawnLink>,
        ) -> Vec<Stamped<T>>,
    ) -> Vec<T> {
        let mut claim = self.kernel.state_mut().take_dist_outbox();
        let taken = take(&mut claim);
        self.kernel.state_mut().restore_dist_outbox(claim);
        taken.into_iter().map(Stamped::into_entry).collect()
    }

    /// Test support: claim only the sends.
    #[doc(hidden)]
    pub fn take_sends(&mut self) -> Vec<PendingOwnedDistSend> {
        self.take_category(DistOutboxClaim::take_sends)
    }

    /// Test support: claim only the monitors.
    #[doc(hidden)]
    pub fn take_monitors(&mut self) -> Vec<PendingDistMonitor> {
        self.take_category(DistOutboxClaim::take_monitors)
    }

    /// Test support: claim only the demonitors.
    #[doc(hidden)]
    pub fn take_demonitors(&mut self) -> Vec<PendingDistDemonitor> {
        self.take_category(DistOutboxClaim::take_demonitors)
    }

    /// Test support: claim only the links.
    #[doc(hidden)]
    pub fn take_links(&mut self) -> Vec<PendingDistLink> {
        self.take_category(DistOutboxClaim::take_links)
    }

    /// Test support: claim only the unlinks.
    #[doc(hidden)]
    pub fn take_unlinks(&mut self) -> Vec<PendingDistUnlink> {
        self.take_category(DistOutboxClaim::take_unlinks)
    }

    /// Test support: claim only the exits.
    #[doc(hidden)]
    pub fn take_exits(&mut self) -> Vec<PendingDistExit> {
        self.take_category(DistOutboxClaim::take_exits)
    }

    /// Test support: claim only the relationship noprocs.
    #[doc(hidden)]
    pub fn take_relationship_noprocs(&mut self) -> Vec<PendingDistRelationshipNoproc> {
        self.take_category(DistOutboxClaim::take_relationship_noprocs)
    }

    /// Test support: claim only the spawn replies.
    #[doc(hidden)]
    pub fn take_spawn_replies(&mut self) -> Vec<PendingDistSpawnReply> {
        self.take_category(DistOutboxClaim::take_spawn_replies)
    }

    /// Test support: claim only the spawn links.
    #[doc(hidden)]
    pub fn take_spawn_links(&mut self) -> Vec<PendingDistSpawnLink> {
        self.take_category(DistOutboxClaim::take_spawn_links)
    }

    /// Test support: claim only the off-VM channel monitors.
    #[doc(hidden)]
    pub fn take_off_vm_channel_monitors(&mut self) -> Vec<PendingOffVmRemoteChannelMonitor> {
        self.take_category(DistOutboxClaim::take_off_vm_monitors)
    }

    /// Test support: claim only the off-VM channel demonitors.
    #[doc(hidden)]
    pub fn take_off_vm_channel_demonitors(&mut self) -> Vec<PendingOffVmRemoteChannelDemonitor> {
        self.take_category(DistOutboxClaim::take_off_vm_demonitors)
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
    pub fn commit_off_vm_channel_call(
        &mut self,
        admission: PreparedOwnedDistSendAdmission,
        payload: ResidentOwnedSendPayload,
    ) {
        self.kernel
            .state_mut()
            .commit_owned_dist_send(admission, payload);
    }

    /// Complete one selected channel call with an owned server-down reason.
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
