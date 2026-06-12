//! Loom concurrency test for the cross-process introspection reply round-trip
//! (observability O4a, ADR 0016 / `docs/design/observability-o4-introspection.md`).
//!
//! Activated by `cfg(loom)`; not compiled or run during a normal `cargo test`.
//! To run:
//!
//! ```text
//! RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources --test loom_introspect_reply
//! ```
//!
//! Loom exhaustively explores every interleaving of the `Mutex` lock/unlock
//! operations across the serve thread and the requester poll thread, catching
//! invariant violations stress-testing would miss. See
//! `docs/stewardship/resilience.md` for the model-checking discipline and the
//! O4 design doc (section 6, "A loom harness for the new request/reply
//! `IntrospectRequest` round-trip") for the scenario this models.
//!
//! # Why this lives in `dreamvm-resources`
//!
//! Same reason as `loom_cross_sched_inbox`: `dreamvm-sched` transitively
//! depends on `tokio::net`, which is `#![cfg(not(loom))]`, so the cross-sched
//! reply transport ([`IntrospectReply`]) lives at layer 5 in `cross_sched.rs`
//! where loom can model-check it.
//!
//! # What is modelled
//!
//! The O4a request/reply round-trip at the reply-cell seam. The requester (the
//! trapped `process_info` BIF) and the target (the interpreter serving the
//! parked request) share an [`IntrospectReply`] cell. The target `deliver`s the
//! computed result on one thread while the requester `take`s (polls its trap)
//! on another, racing.
//!
//! Invariants asserted:
//!
//! - **No loss.** Once the target delivers, the requester eventually observes
//!   the result -- a poll that races ahead of the deliver sees `None`
//!   (Poll::Pending, re-polled next slot); a poll after the deliver sees the
//!   value. Across every interleaving, a post-join take returns the delivered
//!   value.
//! - **No duplication / exactly-once.** The result is observed at most once:
//!   `take` empties the cell, so a second `take` returns `None`. This is the
//!   "no double-resume" guarantee for the trapped requester.

#![cfg(loom)]

use dreamvm_resources::cross_sched::IntrospectReply;
use dreamvm_term::Term;

// ---------------------------------------------------------------------------
// Scenario: the target delivers the result while the requester polls its trap.
//
// The requester polls `take()` on the main thread (modelling
// resume_completed_traps polling the trap future); the target delivers on a
// spawned thread (modelling the interpreter's serve point in the target's
// slot). Loom explores every interleaving of the two against the shared cell.
//
// Invariant 1 (no loss): a post-join take observes the delivered value iff the
//   mid-flight poll did not already consume it -- so exactly one of the two
//   observes it, and the value is never dropped.
// Invariant 2 (exactly-once): the value is observed at most once across the
//   mid-flight poll + the post-join take (no double-resume of the requester).
// ---------------------------------------------------------------------------

#[test]
fn introspect_reply_no_loss_and_exactly_once() {
    loom::model(|| {
        let reply = IntrospectReply::new();
        let serve_side = reply.clone();

        // Target serve point: compute + deliver the snapshot result.
        let h = loom::thread::spawn(move || {
            serve_side.deliver(Term::int(7));
        });

        // Requester trap poll racing the deliver: may see None (Pending) or the
        // value, depending on the interleaving loom picks.
        let mid_flight = reply.take();

        h.join().expect("serve thread panicked");

        // Post-join sweep: whatever the mid-flight poll missed.
        let post_join = reply.take();

        // Invariant 1 (no loss): the value lands in exactly one of the two
        // observations -- it is never dropped.
        let observations: Vec<Term> = [mid_flight, post_join].into_iter().flatten().collect();
        assert_eq!(
            observations.len(),
            1,
            "the delivered result must be observed exactly once (no loss, no dup); \
             observed {observations:?}"
        );
        assert_eq!(
            observations[0],
            Term::int(7),
            "the observed result must be the delivered value"
        );

        // Invariant 2 (exactly-once): the cell is now empty -- a further poll
        // never re-observes the value (no double-resume of the trapped requester).
        assert!(
            reply.take().is_none(),
            "the reply cell must be empty after the result is taken"
        );
    });
}
