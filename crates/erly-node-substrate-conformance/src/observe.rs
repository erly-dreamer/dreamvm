//! Normalized, identity-free observations of what landed in a process mailbox.
//!
//! The signal-conformance scenarios assert on what a watching / linked / trapped
//! process *observes* when another process exits. Those observations arrive
//! through each substrate's own mailbox type with a different read API and a
//! different in-band shape -- most starkly, a non-trapping kill surfaces as a
//! slot-death error on `erly-node-blocking` (`Err(MailboxError::Killed { .. })`)
//! but as an enqueued [`MailboxEvent::Killed`] event on `erly-node-tokio`. To
//! compare outcomes across substrates the battery normalizes every mailbox read
//! into this vocabulary, stripping the substrate-specific identity (pids, refs,
//! sender) that necessarily differs between implementations and keeping only the
//! OTP-observable contract: the *kind* of signal and its *reason* term.

use erly_etf::Term;

/// A single normalized mailbox observation, stripped of substrate-specific
/// identity so outcomes compare across substrates that allocate different
/// pids / refs.
///
/// The sender pid on an `EXIT` / `Killed`, and the monitor ref / object on a
/// `DOWN`, are deliberately dropped: they carry identities a foreign substrate
/// mints differently, so asserting on them would test allocation, not the
/// contract. The `reason` term is retained -- it is the OTP-observable payload a
/// real `gen_server` branches on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Observed {
    /// A regular message term delivered to the mailbox (OTP `Pid ! Msg`).
    Message(Term),
    /// A trapped exit signal: `{'EXIT', From, Reason}` delivered to a process
    /// running with `trap_exit = true`. The process survives; only the reason
    /// is retained.
    Exit {
        /// The exit reason term.
        reason: Term,
    },
    /// The process itself was killed -- a non-trapping exit signal, or the
    /// untrappable `kill` (which OTP rewrites to `killed`). Normalizes the
    /// blocking node's `Err(MailboxError::Killed { reason })` slot-death and the
    /// tokio node's `MailboxEvent::Killed { reason, .. }` event into one shape.
    Killed {
        /// The exit reason term (already `kill`-rewritten-to-`killed` by the
        /// substrate where applicable).
        reason: Term,
    },
    /// A monitor fired `DOWN`. The ref and the down object (pid / `{Name,Node}`)
    /// are dropped; only the reason is retained.
    Down {
        /// The down reason term.
        reason: Term,
    },
}
