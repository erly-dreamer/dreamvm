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
//! sender) that necessarily differs between implementations and keeping only
//! the OTP-observable contract: the *kind* of signal, its *reason* term, and
//! -- for monitor `DOWN` -- whether the monitor was on a pid or a registered
//! name (the structural shape, atom-stable across substrates).

use erly_etf::Term;
use erly_symbols::Atom;

/// A single normalized mailbox observation, stripped of substrate-specific
/// identity so outcomes compare across substrates that allocate different
/// pids / refs.
///
/// Pid identities and monitor refs are dropped: a foreign substrate mints
/// them differently, so asserting on them would test allocation, not the
/// contract. The `reason` term is retained -- it is the OTP-observable
/// payload a real `gen_server` branches on. For monitor `DOWN`, the
/// **shape** of the object is preserved via [`DownTarget`]: an
/// `Atom`-stable name is preserved (since atoms are global identities,
/// not substrate-minted), while the pid in a pid-target DOWN is stripped.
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
    /// A monitor fired `DOWN`. The ref is dropped; the down-object **shape**
    /// is preserved per [`DownTarget`] so name-target DOWNs are
    /// distinguishable from pid-target DOWNs cross-substrate.
    Down {
        /// The down reason term.
        reason: Term,
        /// The shape of the DOWN object.
        target: DownTarget,
    },
}

/// The shape of the `Object` carried in a monitor `DOWN` message.
///
/// OTP's `{'DOWN', Ref, process, Object, Reason}` carries `Object` as either
/// the monitored pid (pid-target monitors) or the `{Name, Node}` 2-tuple
/// (name-target monitors). We strip the pid (substrate-minted, differs across
/// implementations) but preserve the registered name (atom-stable, identical
/// across implementations) so the conformance battery can pin the structural
/// shape OTP guarantees.
///
/// The `Node` half of the name-target form is omitted here: it is always the
/// substrate-under-test's own configured node, recoverable from the subject
/// if a scenario needs it. The shape itself is what differs from a pid-target
/// DOWN.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownTarget {
    /// The monitor was on a pid; the pid itself is dropped (substrate-minted).
    Pid,
    /// The monitor was on a registered name; the name atom is preserved
    /// because atoms are global identities, stable across substrates.
    Name {
        /// The registered name the monitor was on.
        name: Atom,
    },
}
