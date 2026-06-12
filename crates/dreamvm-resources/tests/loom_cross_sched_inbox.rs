//! Loom concurrency test #1 (the inbox harness) for the cross-scheduler signal
//! transport (multi-scheduler R1).
//!
//! Activated by `cfg(loom)`; not compiled or run during a normal `cargo test`.
//! To run:
//!
//! ```text
//! RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources --test loom_cross_sched_inbox
//! ```
//!
//! Loom exhaustively explores every interleaving of the `Mutex` lock/unlock
//! operations across the producer threads, catching invariant violations that
//! stress-testing alone would miss. See `docs/stewardship/resilience.md` for the
//! model-checking discipline and `docs/design/multi-scheduler-runtime.md` (the
//! "loom concurrency-test DoD", harness #1) for the scenario this models.
//!
//! # Why this lives in `dreamvm-resources`
//!
//! `dreamvm-sched` transitively depends on `tokio::net` (via `dreamvm-bif-inet`
//! / `-ssl` / `-port`), and `tokio/src/net/mod.rs` is `#![cfg(not(loom))]` -- so
//! the sched crate cannot compile under `RUSTFLAGS="--cfg loom"`.
//! `dreamvm-resources` has no tokio dependency, so the cross-scheduler payload
//! ([`CrossSchedSignal`]) and its MPSC transport ([`Channel`]) live here (the
//! same layer-5 home as `DistEvent`/`DistInbox`), and this loom harness joins
//! the existing socket-delivery one. `dreamvm-sched::routing` re-exports the
//! types so the routing surface is unified.
//!
//! # What is modelled
//!
//! The cross-scheduler MPSC inbox: two producer schedulers (A, B) push
//! [`CrossSchedSignal`]s to a consumer scheduler C's inbox concurrently, then C
//! (the single consumer, modelled on the main thread) drains. The R1 DoD lands
//! this against `Channel<CrossSchedSignal>` even though only one scheduler
//! exists yet, so the transport is model-checked before the per-scheduler inbox
//! wiring (R2) and the N>1 flip (R6).
//!
//! Invariants asserted:
//!
//! - **No loss / no duplication.** Every pushed signal is drained exactly once
//!   across C's mid-flight drain plus a post-join drain. The total equals the
//!   number pushed.
//! - **Per-sender FIFO.** Signals from a single producer arrive at the consumer
//!   in that producer's push order. A's two sends (serials 1 then 2) are
//!   observed in order; likewise B's (11 then 12). This is the BEAM
//!   message-ordering invariant under concurrency: the channel is FIFO and each
//!   producer pushes in program order.

#![cfg(loom)]

use dreamvm_resources::cross_sched::{Channel, CrossSchedSignal};
use dreamvm_term::{Pid, ReprView, Term};

/// Construct a minimal `Pid` for test use. Loom executes no BEAM bytecode, so
/// any syntactically-valid pid is fine.
fn test_pid(serial: u32) -> Pid {
    let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("valid atom");
    Pid::new(erly_symbols::Pid::new(node, serial, 0, 0))
}

/// A `Send` signal whose `msg` term is the integer `n`, so the drained order is
/// observable.
fn send_sig(target: u32, n: i64) -> CrossSchedSignal {
    CrossSchedSignal::Send {
        target: test_pid(target),
        msg: Term::int(n),
    }
}

/// Extract the integer payload of a `Send` signal (the per-producer sequence
/// marker), for FIFO assertions.
fn send_payload(sig: &CrossSchedSignal) -> i64 {
    match sig {
        CrossSchedSignal::Send { msg, .. } => match msg.view() {
            ReprView::Int(i) => *i,
            other => panic!("expected Int payload, got {other:?}"),
        },
        other => panic!("expected Send signal, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Scenario: two producers push concurrently; the single consumer drains.
//
// Producer A pushes [A1, A2] (serials 1, 2); producer B pushes [B1, B2]
// (serials 11, 12). A mid-flight drain (main thread) races the producers;
// the post-join drain sweeps the remainder.
//
// Invariant 1 (no loss / no dup): the four serials are each observed exactly
//   once across the mid-flight drain + the post-join drain.
// Invariant 2 (per-sender FIFO): within each producer's stream, serials appear
//   in push order across the concatenation (mid-flight ++ post-join).
// ---------------------------------------------------------------------------

#[test]
fn cross_sched_inbox_no_loss_and_per_sender_fifo() {
    loom::model(|| {
        let (tx, rx) = Channel::<CrossSchedSignal>::new();

        let tx_a = tx.clone();
        let tx_b = tx.clone();

        let h_a = loom::thread::spawn(move || {
            tx_a.send(send_sig(100, 1));
            tx_a.send(send_sig(100, 2));
        });
        let h_b = loom::thread::spawn(move || {
            tx_b.send(send_sig(200, 11));
            tx_b.send(send_sig(200, 12));
        });

        // Mid-flight drain: races with the producers (loom explores every
        // interleaving of this drain against the producer pushes).
        let mut observed: Vec<i64> = rx.drain().iter().map(send_payload).collect();

        h_a.join().expect("producer A panicked");
        h_b.join().expect("producer B panicked");

        // Post-join sweep: everything the mid-flight drain missed.
        observed.extend(rx.drain().iter().map(send_payload));
        assert!(
            rx.is_empty(),
            "inbox must be empty after the post-join drain"
        );

        // Invariant 1: no loss / no duplication -- all four signals exactly once.
        let mut sorted = observed.clone();
        sorted.sort_unstable();
        assert_eq!(
            sorted,
            vec![1, 2, 11, 12],
            "every pushed signal must be drained exactly once (no loss, no dup); \
             observed {observed:?}"
        );

        // Invariant 2: per-sender FIFO. A's serials (1, 2) and B's serials
        // (11, 12) must each appear in push order within the observed stream.
        let a_order: Vec<i64> = observed.iter().copied().filter(|&n| n < 10).collect();
        let b_order: Vec<i64> = observed.iter().copied().filter(|&n| n >= 10).collect();
        assert_eq!(a_order, vec![1, 2], "producer A must observe FIFO order");
        assert_eq!(b_order, vec![11, 12], "producer B must observe FIFO order");
    });
}
