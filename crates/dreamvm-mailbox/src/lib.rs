//! Value types for DREAM's selective-receive scan and self-mailbox sweep.
//!
//! This crate defines the small value types a process exchanges with its
//! inbox during a `receive` scan or a synchronous sweep of its own mailbox.
//! The queue itself, the selective-receive save pointer, signal
//! interleaving, scheduling, and delivery belong to `dreamvm-process`; this
//! crate stays pid-agnostic and carries no runtime state.
//!
//! On the BEAM every process owns a mailbox: a FIFO queue of received
//! messages. A `receive` expression scans that queue in arrival order for the
//! first message matching a pattern, removes it, and binds the pattern
//! variable; non-matching messages stay in place for a later scan. A sweep is
//! the same ordered walk, used to relocate or drop buffered messages. The
//! default composition uses it for the legacy controlling-process handoff;
//! selected inet transfer uses a bounded exact-current transaction instead.
//!
//! # Example
//!
//! The types are plain data and construct without a running VM:
//!
//! ```
//! use dreamvm_mailbox::{RecvResult, SweepAction};
//! use dreamvm_term::Term;
//!
//! // One receive scan reports whether it consumed a matching message.
//! match RecvResult::Consumed(Term::int(42)) {
//!     RecvResult::Consumed(msg) => { let _ = msg; }
//!     RecvResult::NoMatch => { /* caller waits, or takes an immediate timeout */ }
//! }
//!
//! // A sweep predicate picks one of three fates per visited message. The
//! // crate is pid-agnostic, so the caller names the forward target type.
//! let keep: SweepAction<u32> = SweepAction::Keep;
//! let remove: SweepAction<u32> = SweepAction::Remove;
//! let forward: SweepAction<u32> = SweepAction::Forward(7);
//! assert_ne!(keep, remove);
//! assert_ne!(remove, forward);
//! ```
//!
//! # Main entry points
//!
//! - [`RecvResult`] reports whether a receive scan consumed a message or
//!   found no match.
//! - [`SweepAction`] describes the fate a sweep predicate chooses for one
//!   message: keep it, remove it, or forward it to a target.
//! - [`SweepRemoval`] carries a removed term together with the action a
//!   sweep took for it, in receive order.
//!
//! # Related crates
//!
//! - `dreamvm-process` owns the inbox queue plus the receive and sweep loops,
//!   signal interleaving, and delivery.
//! - `dreamvm-term` defines the [`Term`] a consumed or removed message carries.
//! - `dreamvm-native` is the facade most application authors use instead of
//!   reaching for this crate directly.
//!
//! # Runtime stance
//!
//! Pure data, no I/O, no async runtime. The crate is generic over the forward
//! target type `F` so it never names a pid type itself. No mailbox capacity is
//! imposed here; the optional `max_message_queue_len` limit is scheduler
//! policy and defaults to off, preserving OTP's unbounded message-count
//! behavior.

use dreamvm_term::Term;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// The action an `Inbox` sweep predicate requests for one message.
///
/// A sweep is a synchronous pass over the running process's own mailbox. The
/// inbox visits messages in receive order and asks the caller to choose one of
/// three outcomes. The default composition uses forwarding for its synchronous
/// `inet` controlling-process sweep; selected inet transfer uses a bounded
/// exact-current transaction above this generic legacy authority. Removal is
/// available to other in-VM mailbox drains.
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
