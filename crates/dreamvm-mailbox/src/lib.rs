//! Shared values for selective receive and self-mailbox sweeps.
//!
//! The queue itself lives in `dreamvm-process::Inbox`. This crate keeps the
//! values exchanged at that boundary small and pid-agnostic:
//!
//! - [`RecvResult`] reports whether a receive scan consumed a message.
//! - [`SweepAction`] and [`SweepRemoval`] describe messages kept, removed, or
//!   forwarded by a synchronous pass over the running process's own inbox.
//!
//! Queue order, the selective-receive save pointer, signal processing,
//! scheduling, and delivery all remain the process runtime's responsibility.

use dreamvm_term::Term;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// The action an `Inbox` sweep predicate requests for one message.
///
/// A sweep is a synchronous pass over the running process's own mailbox. The
/// inbox visits messages in receive order and asks the caller to choose one of
/// three outcomes. DREAM uses forwarding for `inet` controlling-process
/// handoff; removal is available to other in-VM mailbox drains.
///
/// The action is generic over the forward target type `F` so this crate does
/// not have to name a pid type. `dreamvm-process` supplies its canonical pid
/// type and routes forwarding through the normal send path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SweepAction<F> {
    /// Leave the message in place. Its order relative to other kept messages
    /// is preserved.
    Keep,
    /// Remove the message from the mailbox and drop it. No term crosses a
    /// process boundary, so no off-heap detach is needed.
    Remove,
    /// Remove the message here and re-send it to `F`.
    ///
    /// The caller must use the normal send path so term ownership and routing
    /// remain correct. The inbox only returns the removed term and target.
    Forward(F),
}

/// One non-`Keep` outcome returned by the `Inbox` sweep.
///
/// The inbox has already excised the message. The caller either drops the term
/// or routes it to the target carried by [`SweepAction::Forward`]. Results are
/// returned in receive order.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use = "a sweep removal contains a term that must be dropped or forwarded"]
pub struct SweepRemoval<F> {
    /// The removed message term.
    pub term: Term,
    /// The fate the predicate chose: `Remove` (drop) or `Forward(target)`.
    /// `Keep` never appears here -- kept messages stay in the mailbox.
    pub action: SweepAction<F>,
}

/// The outcome of an `Inbox::try_receive` call.
///
/// A miss does not prescribe a scheduling decision: a normal `receive` may
/// suspend, while an `after 0` scan continues immediately.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use = "a receive result may contain a consumed message"]
pub enum RecvResult {
    /// A matching message was found and removed from the mailbox.
    ///
    /// The matched [`Term`] is returned by value; the caller binds it to
    /// the receive pattern variable without a second lookup or side channel.
    ///
    Consumed(Term),
    /// No message in the mailbox matched the predicate.
    ///
    /// The caller decides whether to wait for another message or take an
    /// immediate timeout path.
    NoMatch,
}
