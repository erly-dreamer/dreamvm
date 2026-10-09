//! Loom concurrency test for the cross-process introspection reply round-trip
//! (ADR 0016 and `docs/design/observability/observability-o4-introspection.md`).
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
//! process-introspection design for the request/reply scenario this models.
//!
//! # Why this lives in `dreamvm-resources`
//!
//! Same reason as `loom_cross_sched_inbox`: `dreamvm-sched` transitively
//! depends on `tokio::net`, which is `#![cfg(not(loom))]`, so the cross-sched
//! reply transport ([`ResidentIntrospectReplyAck`]) lives at layer 5
//! in `cross_sched.rs`
//! where loom can model-check it.
//!
//! # What is modelled
//!
//! The request/reply round-trip at the reply-cell seam. The requester and
//! target share the original reply channel. The target consumes the unique
//! [`ResidentIntrospectReplyAck`] into its reply fence, selects a typed snapshot,
//! and completes caller ingress while the requester polls its wait on another
//! thread.
//!
//! Invariants asserted:
//!
//! - **No loss.** Once the target delivers, the requester eventually observes
//!   the result -- a poll that races ahead of the deliver sees `None`
//!   (Poll::Pending, re-polled next slot); a poll after the deliver sees the
//!   snapshot. Across every interleaving, either the racing poll or a post-join
//!   poll receives the selected snapshot.
//! - **No duplication / exactly-once.** The result is observed at most once:
//!   polling consumes the ready result, so a second poll remains pending.
//!   This is the "no double-resume" guarantee for the trapped requester.

#![cfg(loom)]

use dreamvm_resources::cross_sched::{
    ResidentIntrospectReplyAck, ResidentIntrospectReplyWait, ResidentIntrospectResult,
    ResidentTraceInfoSnapshot,
};

fn poll_reply(wait: &mut ResidentIntrospectReplyWait) -> Option<ResidentIntrospectResult> {
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    match std::future::Future::poll(std::pin::Pin::new(wait), &mut context) {
        std::task::Poll::Ready(result) => Some(result),
        std::task::Poll::Pending => None,
    }
}

// ---------------------------------------------------------------------------
// Scenario: the target delivers the result while the requester polls its trap.
//
// The requester polls its wait on the main thread (modelling
// resume_completed_traps polling the trap future); the target delivers on a
// spawned thread (modelling the interpreter's serve point in the target's
// slot). Loom explores every interleaving of the two against the shared cell.
//
// Invariant 1 (no loss): a post-join poll observes the delivered value iff the
//   mid-flight poll did not already consume it -- so exactly one of the two
//   observes it, and the value is never dropped.
// Invariant 2 (exactly-once): the value is observed at most once across the
//   mid-flight poll + the post-join poll (no double-resume of the requester).
// ---------------------------------------------------------------------------

#[test]
fn introspect_reply_no_loss_and_exactly_once() {
    loom::model(|| {
        let (serve_side, mut reply) = ResidentIntrospectReplyAck::channel();

        // Target serve point: compute + deliver the snapshot result.
        let h = loom::thread::spawn(move || {
            let mut fence = serve_side.into_reply_fence();
            fence.select_trace_info(Ok(ResidentTraceInfoSnapshot {
                flags: 7,
                tracer: None,
                sessions: Vec::new(),
            }));
            fence.complete();
        });

        // Requester trap poll racing the deliver: may see None (Pending) or the
        // value, depending on the interleaving loom picks.
        let mid_flight = poll_reply(&mut reply);

        h.join().expect("serve thread panicked");

        // Post-join sweep: whatever the mid-flight poll missed.
        let post_join = poll_reply(&mut reply);

        // Invariant 1 (no loss): the value lands in exactly one of the two
        // observations -- it is never dropped.
        let observations: Vec<ResidentIntrospectResult> =
            [mid_flight, post_join].into_iter().flatten().collect();
        assert_eq!(
            observations.len(),
            1,
            "the delivered result must be observed exactly once (no loss, no dup); \
             observed {} result(s)",
            observations.len()
        );
        assert!(
            matches!(
                &observations[0],
                ResidentIntrospectResult::TraceInfo(Ok(snapshot))
                    if snapshot.flags == 7 && snapshot.tracer.is_none() && snapshot.sessions.is_empty()
            ),
            "the observed result must be the delivered snapshot"
        );

        // Invariant 2 (exactly-once): the cell is now empty; a further poll
        // never re-observes the value (no double-resume of the trapped requester).
        assert!(
            poll_reply(&mut reply).is_none(),
            "the reply cell must be empty after the result is taken"
        );
    });
}
