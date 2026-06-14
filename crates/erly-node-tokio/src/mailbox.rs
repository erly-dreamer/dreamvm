//! Per-pid async mailbox.
//!
//! `AsyncMailbox` is built on `tokio::sync::mpsc` rather than the blocking
//! `Arc<Mutex<VecDeque>>` used by `erly-node-blocking`. Callers `recv().await`
//! or `try_recv()` from their task; the `MailboxManager` sends into the
//! channel's `Sender` half.

use tokio::sync::mpsc;

use erly_etf::Term;
use erly_node_substrate::SystemMessage;
use erly_symbols::Pid;

// ---------------------------------------------------------------------------
// MailboxOverflowPolicy
// ---------------------------------------------------------------------------

/// What to do when a mailbox fills up.
///
/// Currently only `Unbounded` is wired. Bounded drop semantics require a
/// different channel type (`mpsc::Receiver` instead of
/// `mpsc::UnboundedReceiver`) throughout `AsyncMailbox` and `MailboxSlot`,
/// plus a per-task flow-control signal back to the drive loop. The variant
/// is deferred until a consumer with a real backpressure workload anchors
/// the design. See the *Deferred* section of the scope doc.
#[derive(Clone, Default)]
pub enum MailboxOverflowPolicy {
    /// Unbounded mailbox. Matches OTP semantics: no bounds check on enqueue.
    #[default]
    Unbounded,
}

/// Per-pid mailbox configuration.
#[derive(Default)]
pub struct MailboxOptions {
    /// Overflow policy for this mailbox.
    pub policy: MailboxOverflowPolicy,
    /// Whether EXIT signals are delivered as messages.
    pub trap_exit: bool,
}

// ---------------------------------------------------------------------------
// MailboxEvent
// ---------------------------------------------------------------------------

/// Events that can arrive in a pid's mailbox.
#[derive(Debug, Clone)]
pub enum MailboxEvent {
    /// A regular term message.
    Message(Term),
    /// An EXIT signal (only delivered when `trap_exit = true`).
    Exit {
        /// The pid that sent the exit.
        from: Pid,
        /// The exit reason.
        reason: Term,
    },
    /// The subscription was killed (KillSubscription policy fired, or a
    /// non-trapping EXIT terminated the mailbox).
    Killed {
        /// The pid that sent the exit.
        ///
        /// OTP's exit signal is always the 3-tuple `{'EXIT', From, Reason}`
        /// even for a non-trapping process killed by the runtime
        /// (`erl_proc_sig_queue.c` `TUPLE3(.., am_EXIT, xsigd->from, msg)`),
        /// so the sender pid is carried here just as it is on [`Self::Exit`].
        from: Pid,
        /// The exit reason.
        reason: Term,
    },
    /// A monitor fired: the monitored process or name went down.
    ///
    /// Delivered when a monitored local pid's mailbox subscription is removed
    /// (via `Node::exit`) or when a remote monitor fires. At v0.1 (Mode A)
    /// only local-pid monitors produce `MonitorDown` events.
    ///
    /// `target` is the monitored `Object` as it appears in the canonical OTP
    /// `{'DOWN', Ref, Type, Object, Reason}` message per
    /// `erlang.erl:4546-4560`:
    ///
    /// - `MonitorDownTarget::Pid(pid)` when monitoring a process by pid
    ///   (the pid carries its node).
    /// - `MonitorDownTarget::Name { name, node }` when monitoring a process
    ///   by registered name; the node is the node where the registered
    ///   name was looked up.
    ///
    /// Pre-typed at the node layer so consumers can pattern-match the
    /// two shapes without re-decoding the wire tuple, and re-rendering to
    /// the `Term` for inclusion in the `'DOWN'` 5-tuple stays one
    /// `to_term()` call away.
    MonitorDown {
        /// The monitor reference returned by `Node::monitor`.
        ref_: erly_symbols::Ref,
        /// The monitored `Object`.
        target: erly_node_substrate::MonitorDownTarget,
        /// The exit reason.
        reason: Term,
    },
    /// An inbound `gen:call` envelope addressed to this pid.
    ///
    /// Wire shape: `{'$gen_call', {FromPid, Tag}, Request}` per `gen.erl:240-282`.
    /// The node decodes the envelope and delivers it here so host crates
    /// (`erly-genserver-tokio`) do not need to re-decode the raw term.
    /// Reply via `Node::reply_gen_call(&envelope, reply)` where `envelope` is
    /// reconstructed from the fields carried here.
    ///
    /// Only delivered when the target pid has an active mailbox subscription;
    /// otherwise the raw term is delivered as [`Self::Message`].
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
    ///
    /// Only delivered when the target pid has an active mailbox subscription.
    SysCall {
        /// The caller's pid.
        from_pid: Pid,
        /// The reply tag (same shape as gen_call tags).
        tag: crate::gen_call::GenCallTag,
        /// The decoded sys message.
        message: SystemMessage,
    },
}

// ---------------------------------------------------------------------------
// MailboxError
// ---------------------------------------------------------------------------

/// Errors returned by `AsyncMailbox::recv`.
#[derive(Debug)]
pub enum MailboxError {
    /// The sender half was dropped: no more messages will arrive.
    Closed,
}

impl std::fmt::Display for MailboxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed => write!(f, "mailbox channel closed"),
        }
    }
}

impl std::error::Error for MailboxError {}

// ---------------------------------------------------------------------------
// AsyncMailbox
// ---------------------------------------------------------------------------

/// Handle to a per-pid async message queue. Obtained via `Node::subscribe`.
///
/// `recv().await` waits for the next event. `try_recv()` returns immediately.
/// `AsyncMailbox` is `Send` but not `Sync`; only one consumer task should
/// drive a mailbox.
pub struct AsyncMailbox {
    pub(crate) pid: Pid,
    pub(crate) rx: mpsc::UnboundedReceiver<MailboxEvent>,
}

impl AsyncMailbox {
    /// The pid this mailbox belongs to.
    pub fn pid(&self) -> &Pid {
        &self.pid
    }

    /// Wait asynchronously for the next mailbox event.
    ///
    /// Returns `Ok(event)` when a message arrives or `Err(MailboxError::Closed)`
    /// when the sender half has been dropped (the node's core was shut down or
    /// the mailbox slot was unsubscribed).
    pub async fn recv(&mut self) -> Result<MailboxEvent, MailboxError> {
        self.rx.recv().await.ok_or(MailboxError::Closed)
    }

    /// Non-blocking attempt to receive the next event.
    ///
    /// Returns `Ok(Some(event))` if one is queued, `Ok(None)` if the queue is
    /// empty, or `Err(MailboxError::Closed)` if the sender was dropped.
    pub fn try_recv(&mut self) -> Result<Option<MailboxEvent>, MailboxError> {
        match self.rx.try_recv() {
            Ok(ev) => Ok(Some(ev)),
            Err(mpsc::error::TryRecvError::Empty) => Ok(None),
            Err(mpsc::error::TryRecvError::Disconnected) => Err(MailboxError::Closed),
        }
    }
}

// ---------------------------------------------------------------------------
// MailboxSlot (internal)
// ---------------------------------------------------------------------------

/// The sender half of a mailbox channel, held by `MailboxManager`.
pub(crate) struct MailboxSlot {
    pub(crate) tx: mpsc::UnboundedSender<MailboxEvent>,
    pub(crate) trap_exit: bool,
}

// ---------------------------------------------------------------------------
// MailboxManager (internal)
// ---------------------------------------------------------------------------

use std::collections::HashMap;

/// Manages the set of active mailbox subscriptions for a node.
pub(crate) struct MailboxManager {
    slots: HashMap<Pid, MailboxSlot>,
}

impl MailboxManager {
    pub(crate) fn new() -> Self {
        Self {
            slots: HashMap::new(),
        }
    }

    /// Create a mailbox subscription for `pid`.
    ///
    /// Returns the `AsyncMailbox` consumer handle. The corresponding
    /// `MailboxSlot` sender is stored internally. The `options.policy` field
    /// is accepted but currently only `Unbounded` is wired; bounded-drop
    /// semantics are deferred (see the scope doc *Deferred* section).
    pub(crate) fn subscribe(&mut self, pid: Pid, options: MailboxOptions) -> AsyncMailbox {
        let (tx, rx) = mpsc::unbounded_channel();
        self.slots.insert(
            pid.clone(),
            MailboxSlot {
                tx,
                trap_exit: options.trap_exit,
            },
        );
        AsyncMailbox { pid, rx }
    }

    /// Remove the mailbox slot for `pid`. The consumer's `AsyncMailbox::recv`
    /// will return `Err(Closed)` after the slot is removed.
    ///
    /// Called from `NodeCore::terminate_local` as the final teardown step after
    /// a locally-spawned process's links and monitors have been propagated.
    pub(crate) fn unsubscribe(&mut self, pid: &Pid) {
        self.slots.remove(pid);
    }

    /// Deliver `event` to `pid`'s mailbox if subscribed.
    ///
    /// Returns `true` if the slot existed, `false` if not (foreign or
    /// unsubscribed pid).
    pub(crate) fn enqueue(&self, pid: &Pid, event: MailboxEvent) -> bool {
        if let Some(slot) = self.slots.get(pid) {
            // `send` only fails if the receiver is closed; silently drop.
            let _ = slot.tx.send(event);
            true
        } else {
            false
        }
    }

    /// Whether `pid` has a live mailbox subscription.
    pub(crate) fn contains(&self, pid: &Pid) -> bool {
        self.slots.contains_key(pid)
    }

    /// Number of currently-subscribed mailbox slots. Test observability for
    /// leak-checks; not part of the production surface.
    pub(crate) fn len(&self) -> usize {
        self.slots.len()
    }

    /// Return whether the mailbox for `pid` has `trap_exit = true`.
    ///
    /// Returns `false` if `pid` is not subscribed.
    pub(crate) fn trap_exit_for(&self, pid: &Pid) -> bool {
        self.slots.get(pid).map(|s| s.trap_exit).unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mailbox_options_default_is_unbounded_non_trapping() {
        let options = MailboxOptions::default();

        assert!(matches!(options.policy, MailboxOverflowPolicy::Unbounded));
        assert!(!options.trap_exit);
    }
}
