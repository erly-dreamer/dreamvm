//! One owner of a scheduler's process state and its residents.
//!
//! [`ResidentOwner`] is the seam that lets one body run under either physical
//! owner. [`crate::ProcessTable`] owns its residents in a local pid map;
//! after the resident-store switch a scheduler kernel owns them in a slot
//! arena and reaches each one through a run lease. Neither shape appears in
//! this trait: an owner exposes its resident-independent
//! [`ProcessState`](crate::ProcessState) half directly, and every resident is
//! reached through a scoped visitor.
//!
//! The visitor rule is not stylistic. Under the store the resident being
//! exited is leased out of the arena for the duration of its slice and a peer
//! is reached by withdrawing it, so no owner can hand back a
//! `&mut Process` that outlives the call. A body written against this trait
//! therefore compiles unchanged under both owners, which is what removes the
//! possibility of the two diverging.
//!
//! Operations that need both halves at once -- delivery, ingest, routing,
//! tracing -- are owner methods rather than free functions over the pair,
//! because the store reaches them through
//! [`ResidentOps`](crate::ResidentOps) while the table reaches them through
//! its own inherent methods. The state half stays on `ProcessState` and is
//! never absorbed into the resident surface.

use dreamvm_resources::cross_sched::CrossSchedSignal;
use dreamvm_term::{OffHeapTerm, Pid, Ref as DreamRef, Term};

use crate::pid_directory::ResidentCloseClaim;
use crate::{Process, ProcessState, SendError, TrapFuture};

/// The owner of one scheduler's [`ProcessState`] and its resident processes.
///
/// Implemented by [`crate::ProcessTable`] today and by the scheduler kernel
/// after the resident-store switch.
#[doc(hidden)]
pub trait ResidentOwner {
    /// The resident-independent half of this owner.
    fn state(&self) -> &ProcessState;

    /// The resident-independent half of this owner, mutably.
    fn state_mut(&mut self) -> &mut ProcessState;

    /// Read one resident after exact VM-domain validation.
    ///
    /// Returns `None` when the pid names no resident of this owner. No
    /// borrowed resident state may escape `visit`.
    fn with_resident<R>(&self, pid: &Pid, visit: impl FnOnce(&Process) -> R) -> Option<R>;

    /// Write one resident after exact VM-domain validation.
    ///
    /// Returns `None` when the pid names no resident of this owner. No
    /// borrowed resident state may escape `visit`.
    fn with_resident_mut<R>(
        &mut self,
        pid: &Pid,
        visit: impl FnOnce(&mut Process) -> R,
    ) -> Option<R>;

    /// Whether an exact VM-local PID names a resident of this owner.
    fn contains(&self, pid: &Pid) -> bool {
        self.with_resident(pid, |_| ()).is_some()
    }

    /// The provenance-bearing PID stored for a resident.
    ///
    /// Source-erased visible fields are not accepted as lookup authority.
    fn resident_pid(&self, pid: &Pid) -> Option<Pid> {
        self.with_resident(pid, |process| process.pid.clone())
    }

    /// Nominate a resident for a slot-boundary wake.
    ///
    /// The table records a candidate and lets the pool resolve eligibility at
    /// drain time; the store decides eagerly and encodes the answer as queue
    /// membership. Both accept the same nomination.
    fn queue_wakeup(&mut self, pid: Pid);

    /// Queue a BEAM runner abandoned by an exiting fiber for scheduler-side
    /// cancellation.
    fn queue_fiber_apply_cancel(&mut self, runner: Pid);

    /// Take the custom DOWN tag retained for one monitor ref.
    ///
    /// `observer` is the resident that established the monitor and therefore
    /// owns the tag. The standalone table keeps one scheduler-global map and
    /// ignores it; a store owner keeps tags in the observing resident's own
    /// body, so without the owner it could only ever find a tag belonging to
    /// the resident it happens to have leased. Half the exit walk's tag
    /// lookups are for an observer that is not the exiting process.
    fn take_monitor_tag(&mut self, observer: &Pid, monitor_ref: &DreamRef) -> Option<OffHeapTerm>;

    /// Whether `target`'s current home is this owner.
    fn home_is_local(&self, target: &Pid) -> bool;

    /// Route one coordination or delivery signal to a sibling owner.
    ///
    /// Answers `false` when the signal stays on the resident path.
    fn try_route_cross_sched(&self, signal: CrossSchedSignal) -> bool;

    /// Deliver a message to any recognised send target.
    ///
    /// # Errors
    ///
    /// Returns [`SendError::BadTarget`] when `to` is none of the recognised
    /// send-target shapes, so the caller can raise `badarg`.
    fn deliver_send(
        &mut self,
        caller: &Pid,
        to: &Term,
        msg: &Term,
        wake_target_on_success: bool,
    ) -> Result<Option<Pid>, SendError>;

    /// Fold every delivery already admitted for `pid` into its inbox.
    fn ingest(&mut self, pid: &Pid);

    /// Close relationship admission for `pid`, then fold every delivery
    /// admitted first. Answers whether the pid named a resident.
    fn close_inbox_and_ingest(&mut self, pid: &Pid) -> bool;

    /// Notify the installed trace implementation that `msg` became visible in
    /// `target`'s mailbox.
    fn trace_message_enqueued(&mut self, target: &Pid, msg: &Term);

    /// Deliver an introspection reply to its requester, routing it to the
    /// requester's home owner when that is a sibling.
    fn route_or_deliver_introspect_reply(
        &self,
        requester: &Pid,
        req_ref: &DreamRef,
        result: Term,
        cell: &dreamvm_resources::cross_sched::IntrospectReply,
    );

    /// Complete terminal cleanup for the exiting resident.
    ///
    /// Marks it exited, drops its pending-work membership, retires it from
    /// this owner, drops the process record, and publishes `Dead` through
    /// `closing`. A destructor panic is contained until the lifecycle
    /// obligation is settled and then resumed.
    fn retire_exited_resident(&mut self, pid: &Pid, closing: ResidentCloseClaim);

    /// Park one resident on an async BIF trap and publish it for the next
    /// scheduler poll.
    ///
    /// Answers whether the pid named a resident of this owner. This is a
    /// scheduling write plus a publication rather than one operation: the
    /// status flip to `TrapWaiting` names the resident's new run-lane
    /// membership, and the publication marks it as a candidate the trap drain
    /// will revalidate.
    fn install_pending_trap(&mut self, pid: &Pid, future: TrapFuture) -> bool;

    /// Re-publish one resident's still-unconsumed spawn intent.
    ///
    /// A publication only. The intent itself lives on the resident and is
    /// taken by a plain visit.
    fn publish_spawn_intent(&mut self, pid: &Pid);

    /// Drain every published async-trap candidate.
    ///
    /// The drain revalidates each candidate, so a stale publication is
    /// harmless; a MISSING one leaves a `TrapWaiting` resident event-idle
    /// forever, which is why every path returning `Poll::Pending` without an
    /// event to republish it owes a publication.
    fn pids_with_pending_traps(&mut self) -> Vec<Pid>;

    /// Drain every published parked-introspection candidate.
    fn pids_with_pending_introspect(&mut self) -> Vec<Pid>;

    /// Drain every published spawn-intent candidate.
    fn pids_with_spawn_intents(&mut self) -> Vec<Pid>;
}
