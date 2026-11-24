//! The [`ConformanceSubject`] seam: a substrate paired with the
//! ability to drain and normalize one of its mailboxes.
//!
//! The conformance battery is generic over [`ConformanceSubject`]. Each
//! substrate implementor (the erly nodes and the
//! [`StubSubstrate`](super::StubSubstrate)) provides one, wiring its
//! own mailbox read API into the normalized [`Observed`] vocabulary.
//! Because the orphan rule forbids a foreign crate's test from
//! implementing this trait for a foreign node type, callers wrap
//! their node in a local newtype and implement it there (see each
//! node crate's `tests/conformance.rs`).

use dreamvm_core_actor::substrate::NodeSubstrate;

use super::Observed;

/// A [`NodeSubstrate`] under conformance test, plus the
/// substrate-specific knowledge of how to read one of its mailboxes.
///
/// [`substrate`](ConformanceSubject::substrate) borrows the substrate
/// to drive ops against; [`observe`](ConformanceSubject::observe)
/// drains a mailbox the battery is holding. The two are separate so
/// the battery can keep the substrate borrowed for a whole scenario
/// while still draining the mailboxes it owns: `observe` is an
/// associated function (no `self`) so it never aliases the live
/// substrate borrow.
///
/// [`observe`]: ConformanceSubject::observe
pub trait ConformanceSubject {
    /// The substrate under test.
    type Substrate: NodeSubstrate;

    /// Borrow the substrate to drive the scenario's ops against.
    fn substrate(&mut self) -> &mut Self::Substrate;

    /// Drain every *currently-available* event from `mailbox`, normalizing each
    /// into an identity-free [`Observed`].
    ///
    /// Non-blocking: it drains what is immediately available and returns
    /// without waiting. The substrate's native shapes normalize as follows:
    ///
    /// - a regular message -> [`Observed::Message`]
    /// - a trapped exit -> [`Observed::Exit`]
    /// - a non-trapping kill (blocking's `Err(Killed)` slot-death, tokio's
    ///   `Killed` event) -> [`Observed::Killed`]
    /// - a monitor `DOWN` -> [`Observed::Down`]
    fn observe(mailbox: &mut <Self::Substrate as NodeSubstrate>::Mailbox) -> Vec<Observed>;
}
