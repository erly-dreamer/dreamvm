//! One owner of a scheduler's process state and its residents.
//!
//! [`ResidentOwner`] is the seam that lets one body run under either physical
//! owner. A standalone [`crate::ProcessTable`] owns residents in a local pid
//! map; the production scheduler kernel owns them in a slot arena and reaches
//! each one through a run lease. Neither shape appears in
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
//!
//! Term-bearing delivery, timer, spawn, and introspection methods exist only
//! in the unselected implementation. The selected owner surface retains
//! identity and lifecycle operations, while publication that needs a resident
//! value belongs to the scheduler transaction holding the exact process term
//! scope and complete root inventory.
//! This remains an explicit upper
//! conversion boundary until each term-bearing producer and consumer migrate
//! together.

use dreamvm_term::{AtomIndex, Pid, Port as DreamPort, Ref as DreamRef};

use crate::{
    PidMigrationError, PidRouteRelation, PreparedResidentPostleaseReconcile, ResolvedPidRouteState,
};
use crate::{Process, ProcessState, ProcessStatus, TrapFuture};

use dreamvm_resources::PreparedOwnedBatch;

/// The owner of one scheduler's [`ProcessState`] and its resident processes.
///
/// Implemented by standalone [`crate::ProcessTable`] and by the production
/// scheduler kernel.
#[doc(hidden)]
pub trait ResidentOwner {
    /// Owner-private allocation reservation for one exact resident action.
    type PreparedPostleaseReconcile;

    /// Exact existing owner Action/target proof admitted before Link publication.
    type PreparedOwnerLocalArrival;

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

    /// Borrow the independent state and the exact current resident together.
    /// This lets a prepared close withdraw its generation claim only after all
    /// fallible state preparation succeeds under the alias lock.
    fn with_resident_and_state_mut<R>(
        &mut self,
        pid: &Pid,
        visit: impl FnOnce(&mut ProcessState, &mut Process) -> R,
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

    /// Queue a BEAM runner abandoned by an exiting fiber for scheduler-side
    /// cancellation.
    fn queue_fiber_apply_cancel(&mut self, runner: Pid);

    /// Commit allocation-complete abandoned fiber runners.
    fn commit_prepared_fiber_apply_cancels(&mut self, runners: PreparedOwnedBatch<Pid>);

    /// Reserve the owner-private action storage for one exact-route request.
    ///
    /// Failure returns the intact observational request. Success proves the
    /// subsequent commit is allocation-free and infallible, so a producer can
    /// reserve here before mutating resident state or publishing ingress.
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the intact move-only observational request without allocating"
    )]
    fn prepare_postlease_reconcile(
        &mut self,
        request: PreparedResidentPostleaseReconcile,
    ) -> Result<Self::PreparedPostleaseReconcile, PreparedResidentPostleaseReconcile>;

    /// Commit one allocation-complete exact resident action.
    fn commit_postlease_reconcile(&mut self, prepared: Self::PreparedPostleaseReconcile);

    /// Install one exact selected ingress owner claim and its resident Action.
    ///
    /// Arrival is already durable when this runs. The claim carries the exact
    /// route proof backed by the Store's seating-time Action capacity, so the
    /// destination install is allocation-free and infallible.
    fn commit_arrival_owner_claim(&mut self, claim: crate::RoutedArrivalOwnerClaim);

    /// Install or extend the sole routes-disabled local arrival holder and
    /// nominate its resident Action.
    ///
    /// The batch is allocation-complete before the target resident is
    /// withdrawn. Implementations must either commit it under the exact owner
    /// lease or retire it without publishing a partial arrival.
    /// Admit the original target's owner action before entering a lifecycle loan.
    #[allow(
        clippy::result_unit_err,
        reason = "preadmitting the original local arrival action reports only retryable refusal"
    )]
    fn prepare_owner_local_arrival(
        &mut self,
        target: &Pid,
    ) -> Result<Option<Self::PreparedOwnerLocalArrival>, ()>;

    /// Commit only into the exact preadmitted owner action and claim storage.
    /// Refusal returns the batch unchanged; unused storage remains with caller.
    fn commit_prepared_owner_local_arrival(
        &mut self,
        prepared: Self::PreparedOwnerLocalArrival,
        batch: crate::PreparedOwnerLocalArrivalBatch,
        storage: &mut Option<crate::PreparedOwnerLocalArrivalStorage>,
    ) -> std::thread::Result<crate::OwnerLocalArrivalCommit>;

    /// Couple source publication to the original allocation-complete local arrival.
    /// The callback must be allocation-free and must not unwind after publishing effects.
    fn commit_prepared_owner_local_arrival_with(
        &mut self,
        prepared: Self::PreparedOwnerLocalArrival,
        batch: crate::PreparedOwnerLocalArrivalBatch,
        storage: &mut Option<crate::PreparedOwnerLocalArrivalStorage>,
        publish: impl FnOnce() -> bool,
    ) -> std::thread::Result<crate::OwnerLocalArrivalCommit>;

    /// Commit a selected local message with its once-only acceptance mode.
    fn commit_selected_owner_local_message_with<G>(
        &mut self,
        prepared: Self::PreparedOwnerLocalArrival,
        batch: crate::PreparedOwnerLocalArrivalBatch,
        storage: &mut Option<crate::PreparedOwnerLocalArrivalStorage>,
        force_fragment: bool,
        publish: impl FnOnce() -> Option<G>,
        accepted: &mut Option<crate::InboxMessageDataMode>,
    ) -> std::thread::Result<crate::OwnerLocalArrivalCommit>;

    fn commit_owner_local_arrival(
        &mut self,
        target: &Pid,
        batch: crate::PreparedOwnerLocalArrivalBatch,
    ) -> std::thread::Result<crate::OwnerLocalArrivalCommit>;

    /// Observe and double-contain a notification callback panic after an exact
    /// routed record is already durable. The record remains published and is
    /// found by the destination scheduler's bounded poll fallback.
    fn contain_postcommit_routed_wake_incident(&mut self, incident: Box<dyn std::any::Any + Send>) {
        if let Err(later) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
        {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(later)));
        }
    }

    /// Whether `target`'s current home is this owner.
    fn home_is_local(&self, target: &Pid) -> bool;

    /// Admit final suspender-exit timer restoration before withdrawing its hold.
    /// Store owners retain their original General Service; a standalone owner
    /// rearms its local wheel synchronously. Refusal leaves counts untouched.
    fn prepare_suspension_timer_release(&mut self, target: &Pid, suspender: &Pid) -> bool;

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

    /// Re-publish one resident's parked async trap for the next scheduler poll.
    ///
    /// Answers whether the pid named a resident of this owner.
    fn publish_pending_trap(&mut self, pid: &Pid) -> bool;

    /// Consume one requester's pending distributed-spawn reply state.
    ///
    /// A plain resident write: the state lives on the requesting process, put
    /// there when its request went out.
    fn take_dist_spawn_reply_state(
        &mut self,
        requester: &Pid,
        request_ref: &DreamRef,
    ) -> Option<crate::DistSpawnReplyState> {
        self.with_resident_mut(requester, |process| {
            process
                .rare_opt_mut()?
                .dist_spawn_reply_state
                .remove(request_ref)
        })
        .flatten()
    }

    /// Arm one resident's `receive ... after` deadline and retain its resume IP.
    ///
    /// Written once for both owners. A no-op for a pid this owner does not
    /// hold, and the wheel entry it leaves behind in that case is a lazy
    /// tombstone the expiry pass ignores.
    fn arm_receive_timer(&mut self, pid: &Pid, deadline: u64, resume_ip: usize) {
        let Some(resident) = self.resident_pid(pid) else {
            return;
        };
        let timer_ref = self.state_mut().arm_resident_deadline(
            &resident,
            deadline,
            dreamvm_timer::DeliveryKind::ReceiveTimeout,
        );
        self.with_resident_mut(pid, |process| {
            process.flags.receive_timeout_started = true;
            process.receive_timer = Some(timer_ref);
            process.receive_timeout_ip = Some(resume_ip);
        });
        self.state_mut().record_receive_timer_arm();
    }

    /// Arm one resident's native mailbox-await deadline and return its ref.
    ///
    /// The ref is retained by the CALLER on the resident's await state, not on
    /// `receive_timer`, which the bytecode `receive ... after` path owns.
    fn arm_await_timeout(&mut self, pid: &Pid, deadline: u64) -> Option<DreamRef> {
        let resident = self.resident_pid(pid)?;
        Some(self.state_mut().arm_resident_deadline(
            &resident,
            deadline,
            dreamvm_timer::DeliveryKind::AwaitTimeout,
        ))
    }

    /// Arm a deadline that republishes one resident's fiber trap.
    ///
    /// Arming precedes retaining the ref, so a resident that vanished in
    /// between leaves a tombstone rather than a retained ref for a timer that
    /// was never armed.
    fn arm_fiber_wake(&mut self, pid: &Pid, deadline: u64) -> Option<DreamRef> {
        let resident = self.resident_pid(pid)?;
        let timer_ref = self.state_mut().arm_resident_deadline(
            &resident,
            deadline,
            dreamvm_timer::DeliveryKind::FiberWake,
        );
        self.with_resident_mut(pid, |process| {
            process.set_fiber_wake_timer(timer_ref.clone());
        })?;
        Some(timer_ref)
    }

    /// Park one selected sender only after both halves of the port-keyed
    /// relationship have allocation-complete storage.
    #[allow(
        clippy::result_unit_err,
        reason = "allocation refusal preserves the existing port relationship for retry"
    )]
    fn settle_selected_dist_port_suspend(
        &mut self,
        sender: &Pid,
        dist_port: &DreamPort,
    ) -> Result<(), ()> {
        let prepared = self
            .with_resident_mut(sender, |process| {
                if process.flags.async_dist {
                    return Ok(false);
                }
                let busy_ports = &mut process.rare_mut().dist_busy_ports;
                if busy_ports.contains(dist_port) {
                    return Ok(false);
                }
                busy_ports.try_reserve(1).map_err(|_| ())?;
                Ok(true)
            })
            .transpose()?;
        if prepared != Some(true) {
            return Ok(());
        }
        self.state_mut()
            .try_reserve_selected_dist_port_park(dist_port)?;
        let inserted = self
            .with_resident_mut(sender, |process| {
                let inserted = process.rare_mut().dist_busy_ports.insert(dist_port.clone());
                let retained_fiber = process.status == ProcessStatus::TrapWaiting
                    && process.flags.is_fiber
                    && process.pending_trap.is_some();
                if inserted
                    && (retained_fiber
                        || matches!(
                            process.status,
                            ProcessStatus::Created
                                | ProcessStatus::Runnable
                                | ProcessStatus::Running
                        ))
                {
                    process.status = ProcessStatus::Suspended;
                }
                inserted
            })
            .unwrap_or(false);
        if inserted {
            self.state_mut()
                .commit_selected_dist_port_park(sender.clone(), dist_port);
        }
        Ok(())
    }

    /// Retain the exact scheduler-local sender cohort before a selected
    /// resume-all cursor performs its first effect.
    #[allow(
        clippy::result_unit_err,
        reason = "snapshot admission has one opaque allocation refusal before effects"
    )]
    fn try_snapshot_selected_dist_port_parked(
        &self,
        dist_port: &DreamPort,
    ) -> Result<Vec<Pid>, ()> {
        self.state()
            .try_snapshot_selected_dist_port_parked(dist_port)
    }

    /// Remove one selected busy-dist hold after preparing the possible wake.
    ///
    /// The caller advances its durable cursor only after this returns `Ok`.
    /// Allocation failure therefore leaves both forward and reverse holds
    /// intact and the original distribution event at the FIFO head.
    #[allow(
        clippy::result_unit_err,
        reason = "allocation refusal retains both holds and the original FIFO event for retry"
    )]
    fn settle_selected_dist_port_resume_sender(
        &mut self,
        sender: &Pid,
        dist_port: &DreamPort,
    ) -> Result<(), ()> {
        let directory = self.state().pid_directory_handle();
        let route = match directory.resolve_route(sender) {
            Ok(route) => Some(route),
            Err(PidMigrationError::NotLive | PidMigrationError::StaleGeneration) => {
                self.state_mut()
                    .commit_selected_dist_port_resume(sender, dist_port);
                return Ok(());
            }
            Err(PidMigrationError::ForeignPid) => {
                panic!("a selected busy-dist snapshot retained a foreign sender")
            }
            Err(PidMigrationError::RoutesDisabled) => {
                // Without sibling routes, the exact resident visitor is the
                // owner-local authority. Its scheduling write derives the new
                // membership before the reverse hold is withdrawn.
                self.with_resident_mut(sender, |process| {
                    let removed = process
                        .rare_opt_mut()
                        .is_some_and(|rare| rare.dist_busy_ports.remove(dist_port));
                    if removed
                        && !process.has_suspend_hold()
                        && process.status == ProcessStatus::Suspended
                    {
                        process.status = ProcessStatus::Runnable;
                    }
                });
                self.state_mut()
                    .commit_selected_dist_port_resume(sender, dist_port);
                None
            }
            Err(
                PidMigrationError::MissingRoute
                | PidMigrationError::NotActive
                | PidMigrationError::StaleEpoch
                | PidMigrationError::StaleSource
                | PidMigrationError::StaleDestination
                | PidMigrationError::SameDestination
                | PidMigrationError::HomeOutOfRange
                | PidMigrationError::RouteEpochExhausted
                | PidMigrationError::CorruptState,
            ) => return Err(()),
            Err(PidMigrationError::ArrivalIngressInstalled) => return Err(()),
        };
        if let Some(route) = route {
            if matches!(route.state(), ResolvedPidRouteState::Moving { .. }) {
                return Err(());
            }
            let request = PreparedResidentPostleaseReconcile::release_dist_busy_hold(
                route,
                dist_port.clone(),
            );
            let prepared = match self.prepare_postlease_reconcile(request) {
                Ok(prepared) => prepared,
                Err(request) => match directory.re_resolve_route(request.route()) {
                    PidRouteRelation::NotLive
                    | PidRouteRelation::StaleGeneration
                    | PidRouteRelation::StaleProducer => {
                        self.state_mut()
                            .commit_selected_dist_port_resume(sender, dist_port);
                        return Ok(());
                    }
                    PidRouteRelation::Superseded { .. } | PidRouteRelation::UnexpectedMoving => {
                        return Err(());
                    }
                    PidRouteRelation::Current => return Err(()),
                    PidRouteRelation::FutureEpoch | PidRouteRelation::CorruptTransition => {
                        panic!("a selected busy-dist snapshot observed a corrupt sender route")
                    }
                },
            };
            self.commit_postlease_reconcile(prepared);
        }
        let resume_fiber = self
            .with_resident_mut(sender, |process| {
                if process.status != ProcessStatus::Runnable
                    || process.has_suspend_hold()
                    || !process.flags.is_fiber
                    || process.pending_trap.is_none()
                {
                    return false;
                }
                // The body future resumes the fiber; its synthetic bytecode
                // tail remains parked while that exact continuation is live.
                process.status = ProcessStatus::TrapWaiting;
                true
            })
            .unwrap_or(false);
        if resume_fiber {
            assert!(
                self.publish_pending_trap(sender),
                "a resumed fiber retains its prepared trap notification"
            );
        }
        Ok(())
    }

    /// Park one sender on a busy distribution port (`busy_dist_port`).
    ///
    /// Written once for both owners. Idempotent per `(port, sender)`: a sender
    /// already parked on this port adds no second hold, and one already
    /// suspended for another reason stays suspended with an extra hold. An
    /// `async_dist` sender is never parked at all, matching OTP's
    /// `ignore_busy`.
    ///
    /// OTP: `erts_suspend` on the busy up-crossing, which adds the sender to
    /// the distribution entry's suspended set.
    fn suspend_on_dist_port(&mut self, sender: &Pid, dist_port: &DreamPort) {
        let newly = self
            .with_resident_mut(sender, |sender| {
                if sender.flags.async_dist {
                    return false;
                }
                let inserted = sender.rare_mut().dist_busy_ports.insert(dist_port.clone());
                if inserted
                    && matches!(
                        sender.status,
                        ProcessStatus::Created | ProcessStatus::Runnable | ProcessStatus::Running
                    )
                {
                    sender.status = ProcessStatus::Suspended;
                }
                inserted
            })
            .unwrap_or(false);
        if newly {
            self.state_mut().park_sender_on_dist_port(sender, dist_port);
        }
    }

    /// Establish a monitor on a registered name.
    ///
    /// Answers whether the name resolved to a live local target. A `false`
    /// answer leaves no state behind and obliges the caller to fire the
    /// immediate `noproc` DOWN.
    fn monitor_by_name(&mut self, observer: &Pid, name: &AtomIndex, monitor_ref: DreamRef) -> bool;
}
