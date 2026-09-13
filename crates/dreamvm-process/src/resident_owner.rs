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

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_resources::cross_sched::CrossSchedSignal;
use dreamvm_term::{AtomIndex, OffHeapTerm, Pid, Port as DreamPort, Ref as DreamRef, Term};

#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::MsgToken;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::SendError;
#[cfg(feature = "term-heap-kernel-migration")]
use crate::{
    PidMigrationError, PidRouteRelation, PreparedResidentPostleaseReconcile, ResolvedPidRouteState,
};
use crate::{Process, ProcessState, ProcessStatus, TrapFuture};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_resources::PreparedOwnedBatch;

/// The owner of one scheduler's [`ProcessState`] and its resident processes.
///
/// Implemented by standalone [`crate::ProcessTable`] and by the production
/// scheduler kernel.
#[doc(hidden)]
pub trait ResidentOwner {
    /// Owner-private allocation reservation for one exact resident action.
    #[cfg(feature = "term-heap-kernel-migration")]
    type PreparedPostleaseReconcile;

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
    /// A standalone table records a candidate and lets its caller resolve
    /// eligibility at drain time; the production Store decides eagerly and
    /// encodes the answer as queue membership. Both accept the same nomination.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn queue_wakeup(&mut self, pid: Pid);

    /// Queue a BEAM runner abandoned by an exiting fiber for scheduler-side
    /// cancellation.
    fn queue_fiber_apply_cancel(&mut self, runner: Pid);

    /// Commit allocation-complete abandoned fiber runners.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn commit_prepared_fiber_apply_cancels(&mut self, runners: PreparedOwnedBatch<Pid>);

    /// Reserve the owner-private action storage for one exact-route request.
    ///
    /// Failure returns the intact observational request. Success proves the
    /// subsequent commit is allocation-free and infallible, so a producer can
    /// reserve here before mutating resident state or publishing ingress.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn prepare_postlease_reconcile(
        &mut self,
        request: PreparedResidentPostleaseReconcile,
    ) -> Result<Self::PreparedPostleaseReconcile, PreparedResidentPostleaseReconcile>;

    /// Commit one allocation-complete exact resident action.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn commit_postlease_reconcile(&mut self, prepared: Self::PreparedPostleaseReconcile);

    /// Install one exact selected ingress owner claim and its resident Action.
    ///
    /// Arrival is already durable when this runs. The claim carries the exact
    /// route proof backed by the Store's seating-time Action capacity, so the
    /// destination install is allocation-free and infallible.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn commit_arrival_owner_claim(&mut self, claim: crate::RoutedArrivalOwnerClaim);

    /// Install or extend the sole routes-disabled local arrival holder and
    /// nominate its resident Action.
    ///
    /// The batch is allocation-complete before the target resident is
    /// withdrawn. Implementations must either commit it under the exact owner
    /// lease or retire it without publishing a partial arrival.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn commit_owner_local_arrival(
        &mut self,
        target: &Pid,
        batch: crate::PreparedOwnerLocalArrivalBatch,
    ) -> std::thread::Result<crate::OwnerLocalArrivalCommit>;

    /// Observe and double-contain a notification callback panic after an exact
    /// routed record is already durable. The record remains published and is
    /// found by the destination scheduler's bounded poll fallback.
    #[cfg(feature = "term-heap-kernel-migration")]
    fn contain_postcommit_routed_wake_incident(&mut self, incident: Box<dyn std::any::Any + Send>) {
        if let Err(later) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
        {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(later)));
        }
    }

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
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn try_route_cross_sched(&self, signal: CrossSchedSignal) -> bool;

    /// Deliver a message to any recognised send target.
    ///
    /// # Errors
    ///
    /// Returns [`SendError::BadTarget`] when `to` is none of the recognised
    /// send-target shapes, so the caller can raise `badarg`.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_send(
        &mut self,
        caller: &Pid,
        to: &Term,
        msg: &Term,
        wake_target_on_success: bool,
    ) -> Result<Option<Pid>, SendError>;

    /// Fold every delivery already admitted for `pid` into its inbox.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn ingest(&mut self, pid: &Pid);

    /// Close relationship admission for `pid`, then fold every delivery
    /// admitted first. Answers whether the pid named a resident.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn close_inbox_and_ingest(&mut self, pid: &Pid) -> bool;

    /// Notify the installed trace implementation that `msg` became visible in
    /// `target`'s mailbox.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn trace_message_enqueued(&mut self, target: &Pid, msg: &Term);

    /// Deliver an introspection reply to its requester, routing it to the
    /// requester's home owner when that is a sibling.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn route_or_deliver_introspect_reply(
        &self,
        requester: &Pid,
        req_ref: &DreamRef,
        result: Term,
        cell: &dreamvm_resources::cross_sched::IntrospectReply,
    );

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

    /// Deliver one message to a local resident, or route it to the sibling
    /// owner that holds the target.
    ///
    /// Answers the exact resident PID the delivery reached, or `None` for a
    /// target this VM has no owner for at all, which is BEAM's silent drop.
    /// Physical residency is the complete same-owner test: only a resident
    /// miss consults the shared directory.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn route_local_delivery(
        &mut self,
        target: Pid,
        message: &Term,
        token: MsgToken,
        wake_target: bool,
        priority: bool,
    ) -> Option<Pid>;

    /// Deliver one runtime-originated message to an exact local resident.
    ///
    /// An off-VM operation has no executing BEAM process whose seq-trace state
    /// could be read, so this is an ordinary tokenless user send: it resets the
    /// receiver's token, routes across owner boundaries, and wakes the target
    /// without pretending the synthetic wire pid is resident.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_off_vm_send(&mut self, target: &Pid, message: &Term) -> bool {
        self.route_local_delivery(
            target.clone(),
            message,
            MsgToken::from_user_send(None),
            true,
            false,
        )
        .is_some()
    }

    /// Re-publish one resident's parked async trap for the next scheduler poll.
    ///
    /// Answers whether the pid named a resident of this owner.
    fn publish_pending_trap(&mut self, pid: &Pid) -> bool;

    /// Deliver one already-staged message with an explicit token and priority.
    ///
    /// The token is the full tri-state: `Undefined` preserves the receiver's
    /// active token (a system delivery), `Nil` resets it (a tokenless user
    /// send), `Token` installs the carried one. `priority` inserts ahead of
    /// ordinary mailbox traffic (EEP-76). No wake: the caller owns that.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn send_msg_token_prio(
        &mut self,
        target: &Pid,
        msg: &Term,
        token: MsgToken,
        priority: bool,
    ) -> bool;

    /// Deliver one inbound-distribution USER message to a local resident.
    ///
    /// A user message never PRESERVES: a decodable wire token is installed and
    /// anything else resets. The delivery comes from outside any slice, so it
    /// wakes a parked receiver rather than leaving the message to rot.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_external_user(&mut self, target: &Pid, msg: Term, wire_token: Option<Term>) -> bool;

    /// Deliver one inbound-distribution message to a local alias.
    ///
    /// A process alias reaches its owner's signal queue; a channel alias
    /// completes one-shot. An unresolvable alias is a silent drop.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_external_alias(
        &mut self,
        alias: &DreamRef,
        msg: Term,
        wire_token: Option<Term>,
        priority: bool,
    ) -> bool;

    /// Deliver `{'DOWN', Ref, process, Pid, Reason}` for a pid monitor that
    /// resolved while it was still being established.
    ///
    /// Deliberately NOT the semantic surface's
    /// `ResidentOps::deliver_immediate_process_down`, which consumes the
    /// observer's custom `{tag, T}` and nominates nothing. That is correct for
    /// its own caller, where the observer IS the resident running the monitor
    /// BIF. This one is reached from a drain, where the observer may be parked,
    /// so it nominates the wake and traces the enqueue. Folding the two would
    /// change both compared backends identically and lose the wake silently.
    /// Written once for both owners, because every piece it needs is already
    /// on this seam: the atom table from the state half, the observer through
    /// a visit, the nomination, and the trace hook.
    ///
    /// # Panics
    ///
    /// Panics if `reason` is not a valid atom, or if building the DOWN needs
    /// to intern a protocol atom after the VM's atom table reached capacity.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_immediate_pid_down_reason(
        &mut self,
        observer: &Pid,
        monitor_ref: &DreamRef,
        target: &Pid,
        reason: &str,
    ) {
        let reason = erly_symbols::Atom::from_utf8(reason.as_bytes())
            .expect("an immediate DOWN reason must be a valid atom");
        let reason = Term::atom_indexed(dreamvm_term::AtomIndex::pack(reason, 0, 0));
        let down = crate::signal_queue::down_message_with_object(
            monitor_ref,
            Term::pid(target.clone()),
            reason,
            self.state().atom_table(),
        );
        let Some((trace_receive, wake)) = self.with_resident_mut(observer, |observer| {
            let trace = observer.flags.trace_flags != 0;
            observer.push_with_token(down.clone(), None);
            let woke = observer.wake_eligible();
            if woke {
                observer.status = ProcessStatus::Runnable;
            }
            (trace, woke.then(|| observer.pid.clone()))
        }) else {
            return;
        };
        // The flip and the nomination are deliberately both here. A store owner
        // derives queued membership from the flip, so the nomination is an
        // already-honoured request rather than a second schedule; a table owner
        // has no membership and the nomination is the whole answer.
        if let Some(wake) = wake {
            self.queue_wakeup(wake);
        }
        if trace_receive {
            self.trace_message_enqueued(observer, &down);
        }
    }

    /// Admit one BEAM child that has NO local parent.
    ///
    /// The child is seated pending its spawn intent and off every run queue.
    /// The caller owes it the wake nomination; this operation makes none.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnLimitError`] when `+P` admission or resident
    /// publication capacity is exhausted.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn admit_boundary_beam_child(
        &mut self,
        opts: crate::SpawnOpts,
        intent: crate::SpawnIntent,
    ) -> Result<Pid, crate::SpawnLimitError>;

    /// Apply one inbound `DOP_SPAWN_REQUEST` from a peer node.
    ///
    /// Written once for both owners. The requester is on the REMOTE node, so
    /// there is no local parent: OTP creates the child unconditionally and
    /// records an external link to the remote pid rather than refusing the
    /// spawn, and this mirrors that. The wire-supplied group leader is applied
    /// exactly as a local spawn inherits its parent's.
    ///
    /// Options are parsed BEFORE anything is spawned, because OTP answers
    /// `badopt` without creating a child.
    ///
    /// The link and monitor entries recorded here are the local halves. Their
    /// per-connection counterparts, which turn the child's exit into a
    /// `DOP_EXIT` or `DOP_MONITOR_P_EXIT` on the wire, live in the
    /// distribution layer and are the caller's to insert.
    ///
    /// OTP: `dist.c case DOP_SPAWN_REQUEST` calling `erl_create_process` with
    /// `so.parent_id` set to the remote pid, plus
    /// `erts_link_external_create(ERTS_LNK_TYPE_DIST_PROC, ..)` and
    /// `erts_monitor_create(ERTS_MON_TYPE_DIST_PROC, spawn_ref, ..)`.
    #[allow(clippy::too_many_arguments)]
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn apply_dist_spawn_request(
        &mut self,
        remote_parent: &Pid,
        request_ref: &DreamRef,
        group_leader: Pid,
        module: AtomIndex,
        function: AtomIndex,
        args: Vec<Term>,
        options: &Term,
    ) -> crate::DistSpawnOutcome {
        let Ok(parsed) = self.state().parse_dist_spawn_opts(options) else {
            return crate::DistSpawnOutcome::BadOpt;
        };
        let crate::DistSpawnOptions {
            link,
            monitor,
            spawn_opts,
        } = parsed;
        let intent = crate::SpawnIntent::mfa(module, function, args);
        let Ok(child) = self.admit_boundary_beam_child(spawn_opts, intent) else {
            return crate::DistSpawnOutcome::Failed;
        };
        self.with_resident_mut(&child, |process| {
            process.group_leader = Some(group_leader);
            if link {
                process.rare_mut().links.insert(remote_parent.clone());
            }
            if monitor {
                process
                    .rare_mut()
                    .monitors_in
                    .insert(request_ref.clone(), remote_parent.clone());
            }
        });
        self.queue_wakeup(child.clone());
        let child = self
            .resident_pid(&child)
            .expect("a new distributed child remains resident");
        crate::DistSpawnOutcome::Spawned {
            child,
            link_setup: link,
            monitor_setup: monitor,
        }
    }

    /// Retain a custom DOWN tag for one monitor established by `observer`.
    ///
    /// The mirror of [`Self::take_monitor_tag`], and it names the observer for
    /// the same reason: a store owner keeps tags in the observing resident's
    /// own body, and a boundary drain installing a tag has no leased resident
    /// at all. The standalone table keeps one scheduler-global map and ignores
    /// the observer.
    fn insert_monitor_tag_of(&mut self, observer: &Pid, monitor_ref: DreamRef, tag: OffHeapTerm);

    /// Deliver one system message to a local resident and wake it if parked.
    ///
    /// A SYSTEM delivery preserves the receiver's active seq-trace token.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_external(&mut self, target: &Pid, msg: Term) -> bool;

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

    /// Apply one initiator-side distributed-spawn reply.
    ///
    /// Written once for both owners. This is the single owner of pending-state
    /// consumption, local link and monitor installation, late-requester
    /// cleanup, reply policy, and wire-to-internal identity normalisation. It
    /// performs no connection I/O: the caller executes the returned actions on
    /// the peer that supplied the reply.
    ///
    /// The late arm, reached when the requester consumed or lost its reply
    /// state before the reply arrived, produces teardown actions only. It is
    /// the arm where a dropped action is silent: the requester never learns
    /// the child exists, so an uncancelled remote monitor or link leaks until
    /// the connection goes down.
    ///
    /// # Panics
    ///
    /// Never in practice. `abandoned` is a fixed valid atom literal, and every
    /// cleanup record carries an exit reason exactly when it is not abandoned,
    /// which is the only branch that reads one.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn apply_dist_spawn_reply(
        &mut self,
        reply: crate::DistSpawnReplyInput,
    ) -> crate::DistSpawnReplyOutcome {
        use crate::{
            DistMonitorTarget, DistSpawnLinkOutcome, DistSpawnReplyAction, DistSpawnReplyOutcome,
            DistSpawnReplyResult, OutgoingMonitorTarget, PendingDistDemonitor,
            PendingDistSpawnLink, PendingDistSpawnMonitor,
        };
        let crate::DistSpawnReplyInput {
            requester: exact_requester,
            request_ref: exact_request_ref,
            result,
            link_confirmed,
            monitor_confirmed,
        } = reply;
        let mut outcome = DistSpawnReplyOutcome::default();
        let accepted_child = match &result {
            DistSpawnReplyResult::Accepted(child) => Some(child),
            DistSpawnReplyResult::Refused(_) => None,
        };

        let Some(reply_state) =
            self.take_dist_spawn_reply_state(&exact_requester, &exact_request_ref)
        else {
            let Some(cleanup) = self
                .state()
                .take_dist_spawn_cleanup(&exact_requester, &exact_request_ref)
            else {
                return outcome;
            };
            if let Some(exact_child) = accepted_child
                && monitor_confirmed
                && cleanup.monitor
            {
                outcome
                    .actions
                    .push(DistSpawnReplyAction::Demonitor(PendingDistDemonitor {
                        watcher: exact_requester.clone(),
                        target: DistMonitorTarget::Pid(exact_child.clone()),
                        ref_: exact_request_ref.clone(),
                    }));
            }
            if let Some(exact_child) = accepted_child
                && link_confirmed
                && cleanup.link
            {
                let reason = if cleanup.abandoned {
                    OffHeapTerm::detach(&Term::atom(
                        erly_symbols::Atom::from_utf8(b"abandoned")
                            .expect("abandoned is a valid atom"),
                    ))
                } else {
                    cleanup
                        .exit_reason
                        .expect("requester-exit cleanup carries its exit reason")
                };
                outcome
                    .actions
                    .push(DistSpawnReplyAction::Link(PendingDistSpawnLink {
                        peer_node: cleanup.peer_node,
                        requester: exact_requester,
                        child: exact_child.clone(),
                        outcome: DistSpawnLinkOutcome::Exit(reason),
                    }));
            }
            return outcome;
        };

        if let Some(exact_child) = accepted_child
            && link_confirmed
            && reply_state.link
            && self
                .with_resident_mut(&exact_requester, |process| {
                    process.rare_mut().links.insert(exact_child.clone());
                })
                .is_some()
        {
            outcome
                .actions
                .push(DistSpawnReplyAction::Link(PendingDistSpawnLink {
                    peer_node: reply_state.peer_node.clone(),
                    requester: exact_requester.clone(),
                    child: exact_child.clone(),
                    outcome: DistSpawnLinkOutcome::Bind,
                }));
        }

        if let Some(exact_child) = accepted_child
            && monitor_confirmed
            && reply_state.monitor
            && self
                .with_resident_mut(&exact_requester, |process| {
                    process.rare_mut().monitors_out.insert(
                        exact_request_ref.clone(),
                        OutgoingMonitorTarget::Pid(exact_child.clone()),
                    );
                })
                .is_some()
        {
            // The process-owned half alone is not enough. Node-down teardown
            // reads the CONNECTION's local-origin monitor table, and this
            // monitor never sent a `DOP_MONITOR_P` that would have recorded it
            // there, because the peer installed its half before replying. So it
            // is recorded explicitly, exactly as the link arm above does.
            // Without it the requester never receives the `noconnection` DOWN
            // and an `erpc:call` to a node that dies mid-call waits forever.
            outcome
                .actions
                .push(DistSpawnReplyAction::Monitor(PendingDistSpawnMonitor {
                    peer_node: reply_state.peer_node.clone(),
                    watcher: exact_requester.clone(),
                    child: exact_child.clone(),
                    ref_: exact_request_ref.clone(),
                }));
        }
        if accepted_child.is_some()
            && monitor_confirmed
            && reply_state.monitor
            && let Some(tag) = reply_state.monitor_tag
        {
            self.insert_monitor_tag_of(&exact_requester, exact_request_ref.clone(), tag);
        }

        let suppressed = match &result {
            DistSpawnReplyResult::Accepted(_) => reply_state.no_smsg,
            DistSpawnReplyResult::Refused(_) => reply_state.no_emsg,
        };
        if suppressed {
            return outcome;
        }

        let (Ok(ok_atom), Ok(error_atom)) = (
            self.state().atom_table().intern("ok"),
            self.state().atom_table().intern("error"),
        ) else {
            return outcome;
        };
        let reply_tag = reply_state.reply_tag.into_term();
        let message = match result {
            DistSpawnReplyResult::Accepted(exact_child) => Term::tuple(vec![
                reply_tag,
                Term::reference(exact_request_ref.clone()),
                Term::atom_indexed(ok_atom),
                Term::pid(exact_child),
            ]),
            DistSpawnReplyResult::Refused(error_reason) => {
                let reason = self
                    .state()
                    .atom_table()
                    .intern(&error_reason)
                    .unwrap_or_else(|_| error_atom.clone());
                Term::tuple(vec![
                    reply_tag,
                    Term::reference(exact_request_ref.clone()),
                    Term::atom_indexed(error_atom),
                    Term::atom_indexed(reason),
                ])
            }
        };
        if self.deliver_external(&exact_requester, message) {
            outcome.delivered_to = Some(exact_requester);
        }
        outcome
    }

    /// Fire every timer due at `now`, answering how many fired.
    ///
    /// Written once for both owners. Four kinds, and only one of them delivers
    /// a message at all:
    ///
    /// - a `receive ... after` deadline resumes the parked resident past its
    ///   receive block, promoting the stashed resume IP so the scheduler
    ///   restarts it at the `after` clause rather than the `LoopRec`;
    /// - a native mailbox-await deadline flags the await state so slot-entry
    ///   resolution writes `timeout` into X[0];
    /// - a fiber wake republishes the fiber's trap so the scheduler checks the
    ///   parked condition once;
    /// - everything else resolves its destination AT FIRE TIME and delivers,
    ///   which may route to a sibling owner.
    ///
    /// Each of the first three carries a stale-ref guard, because the wheel
    /// keeps lazy tombstones: an entry whose ref no longer matches what the
    /// resident retains belongs to a deadline that was already resolved, and
    /// firing it would resume a resident that is parked on something else.
    ///
    /// OTP: `erl_hl_timer.c`'s callback resolves a registered name through
    /// `erts_whereis_name_to_id` at fire time and delivers through the ordinary
    /// message-send path, so the target may be on any scheduler.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn expire_timers(&mut self, now: u64) -> usize {
        let fired = self.state_mut().take_expired_timers(now);
        let count = fired.len();
        for dreamvm_timer::FiredTimer {
            dest,
            msg,
            timer_ref,
            kind,
        } in fired
        {
            match kind {
                dreamvm_timer::DeliveryKind::ReceiveTimeout => {
                    let Some(target) = self.local_timer_target(&dest) else {
                        continue;
                    };
                    let fired = self.with_resident_mut(&target, |process| {
                        if process.receive_timer.as_ref() != Some(&timer_ref) {
                            return false;
                        }
                        process.receive_timer = None;
                        process.receive_timed_out = process.receive_timeout_ip.take();
                        if process.wake_eligible() {
                            process.status = ProcessStatus::Runnable;
                        }
                        true
                    });
                    if fired == Some(true) {
                        self.queue_wakeup(target);
                    }
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                dreamvm_timer::DeliveryKind::AwaitTimeout => {
                    let Some(target) = self.local_timer_target(&dest) else {
                        continue;
                    };
                    let fired = self.with_resident_mut(&target, |process| {
                        let Some(state) = process.mailbox_await.as_mut() else {
                            return false;
                        };
                        if state.timeout_ref.as_ref() != Some(&timer_ref) {
                            return false;
                        }
                        state.timed_out = true;
                        if process.wake_eligible() {
                            process.status = ProcessStatus::Runnable;
                        }
                        true
                    });
                    if fired == Some(true) {
                        self.queue_wakeup(target);
                    }
                }
                dreamvm_timer::DeliveryKind::FiberWake => {
                    let Some(target) = self.local_timer_target(&dest) else {
                        continue;
                    };
                    // The republication leaves the visit rather than sitting
                    // inside it: it touches only the publication index, never
                    // the resident, so hoisting it changes nothing but the
                    // borrow.
                    let republish = self.with_resident_mut(&target, |process| {
                        if process.fiber_wake_timer() != Some(&timer_ref) {
                            return false;
                        }
                        process.take_fiber_wake_timer();
                        process.flags.is_fiber && process.pending_trap.is_some()
                    });
                    if republish == Some(true) {
                        self.publish_pending_trap(&target);
                    }
                }
                #[cfg(feature = "term-heap-kernel-migration")]
                dreamvm_timer::DeliveryKind::AwaitTimeout => {}
                dreamvm_timer::DeliveryKind::Wrapped | dreamvm_timer::DeliveryKind::Bare => {
                    let Some(target) = self.fired_timer_destination(&dest) else {
                        continue;
                    };
                    let delivered = if matches!(kind, dreamvm_timer::DeliveryKind::Wrapped) {
                        self.state().timeout_tuple(timer_ref, msg)
                    } else {
                        msg
                    };
                    // A timer message is a SYSTEM delivery, so it PRESERVES the
                    // receiver's active seq-trace token.
                    if self
                        .route_local_delivery(
                            target.clone(),
                            &delivered,
                            MsgToken::Undefined,
                            true,
                            false,
                        )
                        .is_some()
                    {
                        // A sibling-owned target was already woken on its own
                        // owner and is not resident here, so this is a no-op
                        // for it.
                        self.with_resident_mut(&target, |process| {
                            if process.wake_eligible() {
                                process.status = ProcessStatus::Runnable;
                            }
                        });
                    }
                }
            }
        }
        count
    }

    /// Narrow one fired timer's destination to a resident of this VM.
    ///
    /// The payload-free deadlines always carry a PID: nothing else can be a
    /// resident.
    fn local_timer_target(&self, dest: &Term) -> Option<Pid> {
        let dreamvm_term::ReprView::Pid(pid) = dest.view() else {
            return None;
        };
        self.state().project_local_pid(pid)
    }

    /// Resolve one fired timer's destination at FIRE time.
    ///
    /// A PID names its target directly; an atom is a registered name resolved
    /// now rather than when the timer was armed. A name bound to a port has no
    /// mailbox, and an unregistered name has no target at all: both are the
    /// dead-destination silent drop.
    fn fired_timer_destination(&self, dest: &Term) -> Option<Pid> {
        match dest.view() {
            dreamvm_term::ReprView::Pid(pid) => self.state().project_local_pid(pid),
            dreamvm_term::ReprView::Atom(name) => match self.state().whereis_name(name) {
                Some(crate::RegName::Pid(pid)) => Some(pid),
                Some(crate::RegName::Port(_)) | None => None,
            },
            _ => None,
        }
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

    /// Deliver `{'DOWN', Ref, process, Pid, noproc}` for a monitor whose local
    /// pid target was already gone when the monitor was established.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn deliver_immediate_pid_down(&mut self, observer: &Pid, monitor_ref: &DreamRef, target: &Pid) {
        self.deliver_immediate_pid_down_reason(observer, monitor_ref, target, "noproc");
    }

    /// Park one selected sender only after both halves of the port-keyed
    /// relationship have allocation-complete storage.
    #[cfg(feature = "term-heap-kernel-migration")]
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
                if inserted
                    && matches!(
                        process.status,
                        ProcessStatus::Created | ProcessStatus::Runnable | ProcessStatus::Running
                    )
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
    #[cfg(feature = "term-heap-kernel-migration")]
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
    #[cfg(feature = "term-heap-kernel-migration")]
    fn settle_selected_dist_port_resume_sender(
        &mut self,
        sender: &Pid,
        dist_port: &DreamPort,
    ) -> Result<(), ()> {
        let directory = self.state().pid_directory_handle();
        let route = match directory.resolve_route(sender) {
            Ok(route) => route,
            Err(PidMigrationError::NotLive | PidMigrationError::StaleGeneration) => {
                self.state_mut()
                    .commit_selected_dist_port_resume(sender, dist_port);
                return Ok(());
            }
            Err(PidMigrationError::ForeignPid) => {
                panic!("a selected busy-dist snapshot retained a foreign sender")
            }
            Err(
                PidMigrationError::RoutesDisabled
                | PidMigrationError::MissingRoute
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
        if matches!(route.state(), ResolvedPidRouteState::Moving { .. }) {
            return Err(());
        }
        let request =
            PreparedResidentPostleaseReconcile::release_dist_busy_hold(route, dist_port.clone());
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

    /// Resume every sender parked on one distribution port.
    ///
    /// Written once for both owners. A sender that still holds another suspend
    /// (an explicit `suspend_process`, or a park on a port that is still busy)
    /// stays suspended; only one whose last hold this releases returns to
    /// `Runnable` and is nominated.
    ///
    /// OTP: the outbound queue draining below `erts_dist_buf_busy_limit / 2`
    /// resumes the whole suspended set in one shot.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn resume_dist_port(&mut self, dist_port: &DreamPort) {
        for sender in self.state_mut().take_dist_port_parked(dist_port) {
            let resumed = self.with_resident_mut(&sender, |process| {
                if let Some(rare) = process.rare_opt_mut() {
                    rare.dist_busy_ports.remove(dist_port);
                }
                if process.has_suspend_hold() || process.status != ProcessStatus::Suspended {
                    return false;
                }
                process.status = ProcessStatus::Runnable;
                true
            });
            if resumed == Some(true) {
                self.queue_wakeup(sender);
            }
        }
    }

    /// Establish a monitor on a registered name.
    ///
    /// Answers whether the name resolved to a live local target. A `false`
    /// answer leaves no state behind and obliges the caller to fire the
    /// immediate `noproc` DOWN.
    fn monitor_by_name(&mut self, observer: &Pid, name: &AtomIndex, monitor_ref: DreamRef) -> bool;
}
