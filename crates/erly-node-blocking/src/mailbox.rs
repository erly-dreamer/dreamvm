use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, LockResult, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use erly_etf::Term;
use erly_symbols::{NodeName, Pid, Ref};

/// What to do when a mailbox fills up.
#[derive(Clone)]
pub enum MailboxOverflowPolicy {
    /// Unbounded mailbox. Matches OTP semantics: no bounds check on enqueue.
    Unbounded,
    /// Apply TCP-level backpressure when any mailbox for the affected peer
    /// connection reaches `high_water`. Reads resume when every
    /// `Backpressure`-policy mailbox drains below its own `low_water`.
    Backpressure {
        /// Stop reading when the mailbox reaches this depth.
        high_water: usize,
        /// Resume reading when the mailbox drains to this depth.
        low_water: usize,
    },
    /// Terminate the subscription when the mailbox exceeds `max`. Linked
    /// peers receive EXIT signals; monitors fire DOWN; `Mailbox` becomes
    /// dead-letter.
    KillSubscription {
        /// Maximum queue depth before termination.
        max: usize,
        /// Exit / DOWN reason delivered to linked / monitoring peers.
        reason: Term,
    },
}

/// Per-pid mailbox configuration used by `Node::subscribe_with_options`.
pub struct MailboxOptions {
    /// Overflow policy for this mailbox.
    pub policy: MailboxOverflowPolicy,
    /// Whether EXIT signals are delivered as messages (`trap_exit = true`)
    /// or terminate the subscription (`trap_exit = false`, the default).
    pub trap_exit: bool,
}

/// The internal slot shared between `MailboxManager` and a `Mailbox` handle.
pub(crate) struct MailboxSlot {
    pub(crate) queue: VecDeque<MailboxEvent>,
    pub(crate) policy: MailboxOverflowPolicy,
    pub(crate) trap_exit: bool,
    /// Set when the subscription is dead-lettered (KillSubscription fired, or
    /// a non-trapping EXIT terminated it). The stored term is the exit reason.
    pub(crate) killed_reason: Option<Term>,
}

impl MailboxSlot {
    pub(crate) fn new(policy: MailboxOverflowPolicy, trap_exit: bool) -> Self {
        Self {
            queue: VecDeque::new(),
            policy,
            trap_exit,
            killed_reason: None,
        }
    }
}

/// A mailbox's guarded state plus the signal used to wake a blocked receiver.
pub(crate) struct MailboxSlotCell {
    state: Mutex<MailboxSlot>,
    ready: Condvar,
}

impl MailboxSlotCell {
    fn new(slot: MailboxSlot) -> Self {
        Self {
            state: Mutex::new(slot),
            ready: Condvar::new(),
        }
    }

    pub(crate) fn lock(&self) -> LockResult<MutexGuard<'_, MailboxSlot>> {
        self.state.lock()
    }
}

/// Handle to a per-pid message queue. Obtained via `Node::subscribe`.
///
/// `Mailbox` is `Send` but not `Sync`: only one caller drives a mailbox.
pub struct Mailbox {
    pub(crate) pid: Pid,
    pub(crate) slot: Arc<MailboxSlotCell>,
}

impl Mailbox {
    /// The pid this mailbox belongs to.
    pub fn pid(&self) -> &Pid {
        &self.pid
    }

    /// Wait for a message up to `timeout`.
    ///
    /// Returns `Ok(Some(event))` when a message arrives, `Ok(None)` when the
    /// timeout elapses with no message, or `Err(MailboxError::Killed)` if the
    /// subscription was terminated.
    ///
    /// Use this when the deadline is doing real work -- a shutdown grace
    /// window to enforce, a caller-supplied `after`. When there is no
    /// deadline and the wake would re-check nothing, use
    /// [`recv_blocking`](Mailbox::recv_blocking) instead.
    pub fn recv(&mut self, timeout: Duration) -> Result<Option<MailboxEvent>, MailboxError> {
        let deadline = Instant::now() + timeout;
        let mut slot = self.slot.lock().expect("mailbox slot lock poisoned");
        loop {
            if let Some(reason) = slot.killed_reason.clone() {
                return Err(MailboxError::Killed { reason });
            }
            if let Some(event) = slot.queue.pop_front() {
                return Ok(Some(event));
            }

            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            let (guard, _) = self
                .slot
                .ready
                .wait_timeout(slot, deadline - now)
                .expect("mailbox slot lock poisoned");
            slot = guard;
        }
    }

    /// Wait for a message with no deadline.
    ///
    /// Returns `Ok(event)` when one arrives, or `Err(MailboxError::Killed)`
    /// if the subscription is torn down while waiting. There is no third
    /// outcome: unlike [`recv`](Mailbox::recv) there is no timeout to elapse.
    ///
    /// This is OTP's `receive` with no `after` clause, and it is what a
    /// caller with genuinely nothing else to do should use. A bounded
    /// `recv(slice)` in a loop that re-checks nothing on each wake is a tick,
    /// and `docs/stewardship/performance-bar.md` bounds the idle state to
    /// ~zero CPU on Pi-class hardware: periodic wakeups are on-demand
    /// triggers, not constant ticks. Parked on the slot's condvar, this
    /// costs nothing until something actually happens.
    ///
    /// # Interruption
    ///
    /// The wait ends on either of the two things that can change the slot:
    /// an enqueue, or the subscription dying (a `KillSubscription` overflow,
    /// or a non-trapping EXIT), which surfaces as
    /// `Err(MailboxError::Killed)`. Both notify the condvar, so neither can
    /// be missed.
    ///
    /// What it will *not* do is wake because someone dropped a `Node`
    /// handle. `Node` is `!Send`, so a mailbox waited on from the node's own
    /// thread can only be fed by events already queued before the wait
    /// began; a mailbox moved to another thread is fed by whichever thread
    /// drives the node. Wait here only where the event you are waiting for
    /// is already in flight, or where another thread drives the node.
    pub fn recv_blocking(&mut self) -> Result<MailboxEvent, MailboxError> {
        let mut slot = self.slot.lock().expect("mailbox slot lock poisoned");
        loop {
            if let Some(reason) = slot.killed_reason.clone() {
                return Err(MailboxError::Killed { reason });
            }
            if let Some(event) = slot.queue.pop_front() {
                return Ok(event);
            }
            slot = self
                .slot
                .ready
                .wait(slot)
                .expect("mailbox slot lock poisoned");
        }
    }

    /// Non-blocking check.
    ///
    /// Returns `Ok(Some(event))` if a message is waiting, `Ok(None)` if the
    /// queue is empty, or `Err(MailboxError::Killed)` if the subscription was
    /// terminated.
    pub fn try_recv(&mut self) -> Result<Option<MailboxEvent>, MailboxError> {
        let mut slot = self.slot.lock().expect("mailbox slot lock poisoned");
        if let Some(reason) = slot.killed_reason.clone() {
            return Err(MailboxError::Killed { reason });
        }
        Ok(slot.queue.pop_front())
    }

    /// Number of pending messages currently queued.
    pub fn len(&self) -> usize {
        let slot = self.slot.lock().expect("mailbox slot lock poisoned");
        slot.queue.len()
    }

    /// Whether the queue is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Toggle the OTP `trap_exit` flag at runtime.
    ///
    /// When `true`, incoming EXIT signals are delivered as
    /// `MailboxEvent::Exit { from, reason }` and the subscription survives.
    /// When `false` (the default), an incoming EXIT terminates the subscription
    /// and the reason propagates outward.
    pub fn set_trap_exit(&mut self, trap: bool) {
        let mut slot = self.slot.lock().expect("mailbox slot lock poisoned");
        slot.trap_exit = trap;
    }

    /// Current `trap_exit` setting.
    pub fn trap_exit(&self) -> bool {
        let slot = self.slot.lock().expect("mailbox slot lock poisoned");
        slot.trap_exit
    }
}

/// Error returned by `Mailbox::recv` and `Mailbox::try_recv`.
#[derive(Debug)]
pub enum MailboxError {
    /// The subscription was terminated by a `KillSubscription` overflow policy.
    Killed {
        /// The configured exit reason.
        reason: Term,
    },
}

/// An event delivered to a [`Mailbox`].
#[derive(Debug)]
pub enum MailboxEvent {
    /// A regular Erlang message.
    Message(Term),
    /// An EXIT signal from a linked process.
    Exit {
        /// The process that exited.
        from: Pid,
        /// The exit reason.
        reason: Term,
    },
    /// A monitor fired DOWN.
    MonitorDown {
        /// The monitor reference.
        ref_: Ref,
        /// The monitored object (pid for a pid-target monitor; `{Name, Node}`
        /// for a name-target monitor) per `erl_proc_sig_queue.c:4946-4960`.
        target: erly_node_substrate::MonitorDownTarget,
        /// The down reason.
        reason: Term,
    },
    /// An inbound `gen:call` envelope addressed to this pid.
    ///
    /// Wire shape: `{'$gen_call', {FromPid, Tag}, Request}` per `gen.erl:240-282`.
    /// The node decodes the envelope and delivers it here so host crates
    /// (`erly-genserver-blocking`) do not need to re-decode the raw term.
    /// Reply via `Node::reply_gen_call(&envelope, reply)` where `envelope` is
    /// reconstructed from the fields carried here.
    GenCall {
        /// The decoded gen_call envelope (from_pid, tag, request).
        envelope: crate::gen_call::GenCallEnvelope,
    },
    /// An inbound `sys`-protocol message addressed to this pid.
    ///
    /// Wire shape: `{system, {FromPid, Tag}, Request}` per `sys.erl:748-758`.
    /// Delivered in place of (and NOT in addition to) the node-level
    /// `SystemMessageHandler` when the target pid has an active mailbox
    /// subscription. Reply via `Node::reply_gen_call` with a `GenCallEnvelope`
    /// reconstructed from `from_pid` and `tag`.
    SysCall {
        /// The caller's pid.
        from_pid: Pid,
        /// The reply tag (same shape as gen_call tags).
        tag: crate::gen_call::GenCallTag,
        /// The decoded sys message.
        message: crate::system::SystemMessage,
    },
}

/// Result of a `MailboxManager::enqueue` call, used by the poll loop to decide
/// whether to pause or kill a connection.
pub(crate) enum EnqueueOutcome {
    /// Message was enqueued; no policy action needed.
    Ok,
    /// `Backpressure` high-water crossed for the first time on this slot.
    BackpressureEngaged,
    /// `KillSubscription` fired; the slot is now dead-letter.
    Killed,
}

/// Manages all per-pid mailbox slots owned by this node.
///
/// Each slot is an `Arc<MailboxSlotCell>` shared with the `Mailbox` handle
/// given to the caller. All operations are O(1) amortised.
pub(crate) struct MailboxManager {
    slots: HashMap<Pid, Arc<MailboxSlotCell>>,
    /// Tracks which pids have `Backpressure` policy and are currently paused
    /// (above high_water), keyed by the peer node they receive from.
    backpressure_paused: HashMap<NodeName, Vec<Pid>>,
}

impl MailboxManager {
    pub(crate) fn new() -> Self {
        Self {
            slots: HashMap::new(),
            backpressure_paused: HashMap::new(),
        }
    }

    /// Register a new subscription, returning the shared slot arc and the
    /// `Mailbox` handle.
    pub(crate) fn subscribe(
        &mut self,
        pid: Pid,
        options: MailboxOptions,
    ) -> (Arc<MailboxSlotCell>, Mailbox) {
        let slot = Arc::new(MailboxSlotCell::new(MailboxSlot::new(
            options.policy,
            options.trap_exit,
        )));
        self.slots.insert(pid.clone(), Arc::clone(&slot));
        let handle = Mailbox {
            pid,
            slot: Arc::clone(&slot),
        };
        (slot, handle)
    }

    /// Remove a subscription.
    #[allow(dead_code)]
    pub(crate) fn remove(&mut self, pid: &Pid) {
        self.slots.remove(pid);
    }

    /// Remove `pid`'s mailbox slot.
    ///
    /// Mirror of [`MailboxManager::subscribe`] for the client-drop path: a
    /// Node-hosted client unregisters its allocated pid when it is dropped.
    #[allow(dead_code)]
    pub(crate) fn unsubscribe(&mut self, pid: &Pid) {
        self.slots.remove(pid);
    }

    /// Whether `pid` has an active subscription.
    pub(crate) fn is_subscribed(&self, pid: &Pid) -> bool {
        self.slots.contains_key(pid)
    }

    /// Enqueue a `MailboxEvent` for `pid`.
    ///
    /// Returns the appropriate `EnqueueOutcome` so the caller can decide
    /// whether to engage backpressure or kill the slot. Returns `None` if
    /// the pid is not subscribed (drop silently).
    pub(crate) fn enqueue(
        &mut self,
        pid: &Pid,
        event: MailboxEvent,
        from_peer: Option<&NodeName>,
    ) -> Option<EnqueueOutcome> {
        let arc = self.slots.get(pid)?;
        let mut slot = arc.lock().expect("mailbox slot lock poisoned");

        // Dead subscription: drop silently.
        if slot.killed_reason.is_some() {
            return Some(EnqueueOutcome::Ok);
        }

        slot.queue.push_back(event);
        let len = slot.queue.len();

        let outcome = match &slot.policy {
            MailboxOverflowPolicy::Unbounded => EnqueueOutcome::Ok,

            MailboxOverflowPolicy::Backpressure { high_water, .. } => {
                let hw = *high_water;
                if len >= hw {
                    // Record the pid as paused for this peer so the poll loop
                    // can skip reading from that peer's connection.
                    if let Some(peer) = from_peer {
                        let paused = self.backpressure_paused.entry(peer.clone()).or_default();
                        if !paused.contains(pid) {
                            paused.push(pid.clone());
                            EnqueueOutcome::BackpressureEngaged
                        } else {
                            EnqueueOutcome::Ok
                        }
                    } else {
                        EnqueueOutcome::Ok
                    }
                } else {
                    EnqueueOutcome::Ok
                }
            }

            MailboxOverflowPolicy::KillSubscription { max, reason } => {
                if len > *max {
                    slot.killed_reason = Some(reason.clone());
                    EnqueueOutcome::Killed
                } else {
                    EnqueueOutcome::Ok
                }
            }
        };
        let killed = matches!(outcome, EnqueueOutcome::Killed);
        drop(slot);
        if killed {
            arc.ready.notify_all();
        } else {
            arc.ready.notify_one();
        }
        Some(outcome)
    }

    /// Kill a slot directly (e.g., from EXIT propagation when trap_exit=false).
    /// Returns the reason that was set, or `None` if already dead or unsubscribed.
    pub(crate) fn kill_slot(&mut self, pid: &Pid, reason: Term) -> Option<Term> {
        let arc = self.slots.get(pid)?;
        let mut slot = arc.lock().expect("mailbox slot lock poisoned");
        if slot.killed_reason.is_some() {
            return None;
        }
        slot.killed_reason = Some(reason.clone());
        drop(slot);
        arc.ready.notify_all();
        Some(reason)
    }

    /// Returns whether reading from `peer` should be paused.
    ///
    /// True when at least one `Backpressure`-policy mailbox receiving from
    /// `peer` is above its `high_water`.
    pub(crate) fn is_paused_for_peer(&self, peer: &NodeName) -> bool {
        self.backpressure_paused
            .get(peer)
            .map(|v| !v.is_empty())
            .unwrap_or(false)
    }

    /// Check whether all `Backpressure`-policy mailboxes for `peer` have
    /// drained below their `low_water`. If so, remove them from the paused set
    /// and return `true` (reads should resume). Returns `false` if any mailbox
    /// on `peer` is still above its `low_water`.
    ///
    /// Dead-slot path: if every paused slot for `peer` is dead (`killed_reason`
    /// set), the peer is removed from `backpressure_paused` **without** emitting
    /// a `BackpressureReleased` signal (return value `false`). Dead slots never
    /// held a live queue; there is nothing to release. The caller distinguishes
    /// "true release" from "dead-only cleanup" via the return value.
    pub(crate) fn check_backpressure_release(&mut self, peer: &NodeName) -> bool {
        let (peer_key, mut paused) = match self.backpressure_paused.remove_entry(peer) {
            Some((peer_key, paused)) if !paused.is_empty() => (peer_key, paused),
            _ => return false,
        };

        let mut live_paused_count = 0;
        paused.retain(|pid| {
            if let Some(arc) = self.slots.get(pid) {
                let slot = arc.lock().expect("mailbox slot lock poisoned");
                if slot.killed_reason.is_some() {
                    // Dead slot: no longer contributes to backpressure.
                    return false;
                }
                live_paused_count += 1;
                // OTP releases busy when qsize < erts_dist_buf_busy_limit
                // (strict <, dist.c:4171). At exactly low_water, release fires.
                if let MailboxOverflowPolicy::Backpressure { low_water, .. } = &slot.policy
                    && slot.queue.len() > *low_water
                {
                    return true;
                }
            }
            false
        });

        if paused.is_empty() {
            // Only signal a true release when at least one live slot was paused
            // at the start of this call. If all paused slots were already dead,
            // this is dead-slot cleanup, not a backpressure release.
            live_paused_count > 0
        } else {
            self.backpressure_paused.insert(peer_key, paused);
            false
        }
    }

    /// Get a clone of the shared slot for direct state inspection.
    pub(crate) fn slot_arc(&self, pid: &Pid) -> Option<Arc<MailboxSlotCell>> {
        self.slots.get(pid).cloned()
    }

    /// All currently-subscribed pids.
    pub(crate) fn all_pids(&self) -> Vec<Pid> {
        self.slots.keys().cloned().collect()
    }
}

#[cfg(test)]
mod backpressure_tests {
    use super::*;
    use erly_symbols::Atom;
    use std::sync::mpsc;
    use std::thread;

    fn node(s: &str) -> NodeName {
        NodeName::parse(s).expect("valid node name")
    }

    fn pid(id: u32) -> Pid {
        Pid::new(Atom::known("n@h"), id, 0, 1)
    }

    #[test]
    fn blocked_receiver_wakes_on_enqueue() {
        let p = pid(1);
        let mut mgr = MailboxManager::new();
        let (_, mut mailbox) = mgr.subscribe(
            p.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );
        let (waiting_tx, waiting_rx) = mpsc::channel();
        let receiver = thread::spawn(move || {
            waiting_tx.send(()).unwrap();
            mailbox.recv(Duration::from_secs(5))
        });

        waiting_rx.recv().unwrap();
        thread::sleep(Duration::from_millis(10));
        mgr.enqueue(&p, msg(), None);

        assert!(matches!(
            receiver.join().unwrap(),
            Ok(Some(MailboxEvent::Message(_)))
        ));
    }

    #[test]
    fn blocked_receiver_wakes_when_mailbox_is_killed() {
        let p = pid(2);
        let mut mgr = MailboxManager::new();
        let (_, mut mailbox) = mgr.subscribe(
            p.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );
        let (waiting_tx, waiting_rx) = mpsc::channel();
        let receiver = thread::spawn(move || {
            waiting_tx.send(()).unwrap();
            mailbox.recv(Duration::from_secs(5))
        });

        waiting_rx.recv().unwrap();
        thread::sleep(Duration::from_millis(10));
        let reason = Term::Atom(Atom::known("shutdown"));
        mgr.kill_slot(&p, reason.clone());

        assert!(matches!(
            receiver.join().unwrap(),
            Err(MailboxError::Killed { reason: observed }) if observed == reason
        ));
    }

    /// `recv_blocking` parks with no deadline and still wakes on an enqueue.
    /// This is the wake path a host with nothing else to do relies on instead
    /// of a periodic `recv(slice)`.
    #[test]
    fn deadline_less_receiver_wakes_on_enqueue() {
        let p = pid(3);
        let mut mgr = MailboxManager::new();
        let (_, mut mailbox) = mgr.subscribe(
            p.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );
        let (waiting_tx, waiting_rx) = mpsc::channel();
        let receiver = thread::spawn(move || {
            waiting_tx.send(()).unwrap();
            mailbox.recv_blocking()
        });

        waiting_rx.recv().unwrap();
        thread::sleep(Duration::from_millis(10));
        mgr.enqueue(&p, msg(), None);

        assert!(matches!(
            receiver.join().unwrap(),
            Ok(MailboxEvent::Message(_))
        ));
    }

    /// The interruption half of the contract: a deadline-less wait must still
    /// be breakable, or a host that parks forever cannot be told to stop.
    /// Tearing the subscription down is what breaks it.
    #[test]
    fn deadline_less_receiver_wakes_when_mailbox_is_killed() {
        let p = pid(4);
        let mut mgr = MailboxManager::new();
        let (_, mut mailbox) = mgr.subscribe(
            p.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );
        let (waiting_tx, waiting_rx) = mpsc::channel();
        let receiver = thread::spawn(move || {
            waiting_tx.send(()).unwrap();
            mailbox.recv_blocking()
        });

        waiting_rx.recv().unwrap();
        thread::sleep(Duration::from_millis(10));
        let reason = Term::Atom(Atom::known("shutdown"));
        mgr.kill_slot(&p, reason.clone());

        assert!(matches!(
            receiver.join().unwrap(),
            Err(MailboxError::Killed { reason: observed }) if observed == reason
        ));
    }

    /// An event queued before the wait began returns without ever parking,
    /// and a slot already dead returns `Killed` the same way. Both matter for
    /// the single-threaded case: on a `!Send` `Node` these are the only
    /// outcomes available.
    #[test]
    fn deadline_less_recv_drains_what_is_already_there() {
        let p = pid(5);
        let mut mgr = MailboxManager::new();
        let (_, mut mailbox) = mgr.subscribe(
            p.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        );
        mgr.enqueue(&p, msg(), None);
        assert!(matches!(
            mailbox.recv_blocking(),
            Ok(MailboxEvent::Message(_))
        ));

        let reason = Term::Atom(Atom::known("shutdown"));
        mgr.kill_slot(&p, reason.clone());
        assert!(matches!(
            mailbox.recv_blocking(),
            Err(MailboxError::Killed { reason: observed }) if observed == reason
        ));
    }

    fn bp_policy(high_water: usize, low_water: usize) -> MailboxOverflowPolicy {
        MailboxOverflowPolicy::Backpressure {
            high_water,
            low_water,
        }
    }

    fn msg() -> MailboxEvent {
        MailboxEvent::Message(erly_etf::Term::Nil)
    }

    /// F-0003: at exactly low_water, release fires (OTP strict-< semantic).
    ///
    /// Before the fix, the condition was `>= low_water`, so a queue at exactly
    /// `low_water` kept the peer paused. After the fix it is `> low_water`, so
    /// a queue of exactly `low_water` passes the threshold and releases.
    #[test]
    fn release_fires_at_exactly_low_water() {
        let peer = node("peer@127.0.0.1");
        let p = pid(1);
        let mut mgr = MailboxManager::new();
        let _opts = MailboxOptions {
            policy: bp_policy(3, 5),
            trap_exit: false,
        };
        // Use high_water=5, low_water=2 so filling to 5 triggers pause and
        // draining to exactly 2 should release.
        let opts = MailboxOptions {
            policy: bp_policy(5, 2),
            trap_exit: false,
        };
        mgr.subscribe(p.clone(), opts);

        // Fill past high_water to engage backpressure.
        for _ in 0..5 {
            mgr.enqueue(&p, msg(), Some(&peer));
        }
        assert!(
            mgr.is_paused_for_peer(&peer),
            "expected paused after filling to high_water"
        );

        // Drain queue down to exactly low_water = 2 by removing 3 items.
        {
            let arc = mgr.slots.get(&p).unwrap();
            let mut slot = arc.lock().unwrap();
            slot.queue.drain(..3);
            assert_eq!(slot.queue.len(), 2);
        }

        // At exactly low_water, check_backpressure_release must return true and
        // remove the peer from the paused set.
        let released = mgr.check_backpressure_release(&peer);
        assert!(released, "expected release at exactly low_water");
        assert!(
            !mgr.is_paused_for_peer(&peer),
            "peer should no longer be paused after release"
        );
    }

    /// F-0004: dead-only paused slots do not emit a spurious
    /// MailboxBackpressureReleased signal (check_backpressure_release returns
    /// false when all paused slots are dead).
    ///
    /// Before the fix the loop skipped dead slots with `continue`, left
    /// `still_paused` empty, and the `is_empty()` branch returned `true` --
    /// firing a spurious release event even though no live buffer drained.
    #[test]
    fn dead_only_paused_slots_do_not_release() {
        let peer = node("peer@127.0.0.1");
        let p = pid(2);
        let mut mgr = MailboxManager::new();
        let opts = MailboxOptions {
            policy: bp_policy(5, 2),
            trap_exit: false,
        };
        mgr.subscribe(p.clone(), opts);

        // Fill past high_water to engage backpressure.
        for _ in 0..5 {
            mgr.enqueue(&p, msg(), Some(&peer));
        }
        assert!(mgr.is_paused_for_peer(&peer), "expected paused");

        // Kill the slot (simulates KillSubscription or EXIT).
        {
            let arc = mgr.slots.get(&p).unwrap();
            let mut slot = arc.lock().unwrap();
            slot.killed_reason = Some(erly_etf::Term::Nil);
        }

        // check_backpressure_release must return false (no live buffer drained)
        // even though the peer is removed from the paused map.
        let released = mgr.check_backpressure_release(&peer);
        assert!(
            !released,
            "dead-only paused slots must not emit a spurious release"
        );
        // The peer should still be removed from the paused map (cleanup still
        // happens).
        assert!(
            !mgr.is_paused_for_peer(&peer),
            "peer should be removed from paused map even on dead-only path"
        );
    }
}
