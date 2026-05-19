use rizer_etf::Term;
use rizer_symbols::{NodeName, Pid, Ref};

use crate::events::NodeDownReason;

/// What to do when a mailbox fills up.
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

/// Handle to a per-pid message queue.
///
/// Obtained via `Node::subscribe`. The recv/try_recv surface and the
/// full overflow-policy machinery land in chunk 3.
pub struct Mailbox {
    pub(crate) _pid: Pid,
}

/// Error returned by `Mailbox::recv` and `Mailbox::try_recv`.
pub enum MailboxError {
    /// The subscription was terminated by a `KillSubscription` overflow policy.
    Killed {
        /// The configured exit reason.
        reason: Term,
    },
}

/// An event delivered to a [`Mailbox`].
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
