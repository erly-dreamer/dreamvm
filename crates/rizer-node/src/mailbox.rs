use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rizer_etf::Term;
use rizer_symbols::{NodeName, Pid, Ref};

use crate::events::NodeDownReason;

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

/// Handle to a per-pid message queue. Obtained via `Node::subscribe`.
///
/// `Mailbox` is `Send` but not `Sync`: only one consumer drives a mailbox.
pub struct Mailbox {
    pub(crate) pid: Pid,
    pub(crate) slot: Arc<Mutex<MailboxSlot>>,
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
    pub fn recv(&mut self, timeout: Duration) -> Result<Option<MailboxEvent>, MailboxError> {
        let deadline = Instant::now() + timeout;
        loop {
            {
                let mut slot = self.slot.lock().expect("mailbox slot lock poisoned");
                if let Some(reason) = slot.killed_reason.clone() {
                    return Err(MailboxError::Killed { reason });
                }
                if let Some(event) = slot.queue.pop_front() {
                    return Ok(Some(event));
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(1));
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
        /// The monitored object (pid or name tuple).
        target: Term,
        /// The down reason.
        reason: Term,
    },
    /// A peer node came up (requires `monitor_nodes` subscription).
    NodeUp(NodeName),
    /// A peer node went down.
    NodeDown {
        /// The node that disconnected.
        node: NodeName,
        /// Why it disconnected.
        reason: NodeDownReason,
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
/// Each slot is an `Arc<Mutex<MailboxSlot>>` shared with the `Mailbox` handle
/// given to the consumer. All operations are O(1) amortised.
pub(crate) struct MailboxManager {
    slots: HashMap<Pid, Arc<Mutex<MailboxSlot>>>,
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
    ) -> (Arc<Mutex<MailboxSlot>>, Mailbox) {
        let slot = Arc::new(Mutex::new(MailboxSlot::new(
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

        match &slot.policy {
            MailboxOverflowPolicy::Unbounded => Some(EnqueueOutcome::Ok),

            MailboxOverflowPolicy::Backpressure { high_water, .. } => {
                let hw = *high_water;
                if len >= hw {
                    // Record the pid as paused for this peer so the poll loop
                    // can skip reading from that peer's connection.
                    if let Some(peer) = from_peer {
                        let paused = self.backpressure_paused.entry(peer.clone()).or_default();
                        if !paused.contains(pid) {
                            paused.push(pid.clone());
                            return Some(EnqueueOutcome::BackpressureEngaged);
                        }
                    }
                    Some(EnqueueOutcome::Ok)
                } else {
                    Some(EnqueueOutcome::Ok)
                }
            }

            MailboxOverflowPolicy::KillSubscription { max, reason } => {
                if len > *max {
                    slot.killed_reason = Some(reason.clone());
                    Some(EnqueueOutcome::Killed)
                } else {
                    Some(EnqueueOutcome::Ok)
                }
            }
        }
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
    pub(crate) fn check_backpressure_release(&mut self, peer: &NodeName) -> bool {
        let paused = match self.backpressure_paused.get(peer) {
            Some(p) if !p.is_empty() => p.clone(),
            _ => return false,
        };

        let mut still_paused: Vec<Pid> = Vec::new();
        for pid in &paused {
            if let Some(arc) = self.slots.get(pid) {
                let slot = arc.lock().expect("mailbox slot lock poisoned");
                if slot.killed_reason.is_some() {
                    // Dead slot: no longer contributes to backpressure.
                    continue;
                }
                if let MailboxOverflowPolicy::Backpressure { low_water, .. } = &slot.policy
                    && slot.queue.len() >= *low_water
                {
                    still_paused.push(pid.clone());
                }
            }
        }

        if still_paused.is_empty() {
            self.backpressure_paused.remove(peer);
            true
        } else {
            *self.backpressure_paused.get_mut(peer).unwrap() = still_paused;
            false
        }
    }

    /// Get a clone of the Arc for direct operations (e.g., push an EXIT into
    /// the slot regardless of policy when trap_exit=true).
    pub(crate) fn slot_arc(&self, pid: &Pid) -> Option<Arc<Mutex<MailboxSlot>>> {
        self.slots.get(pid).cloned()
    }

    /// All currently-subscribed pids.
    pub(crate) fn all_pids(&self) -> Vec<Pid> {
        self.slots.keys().cloned().collect()
    }
}
