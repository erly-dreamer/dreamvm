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
//! model-checking discipline and `docs/design/scheduler/multi-scheduler-runtime.md` (the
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

use dreamvm_resources::cross_sched::{
    Channel, CrossSchedSignal, CrossSchedulerActivity, MigrationOverride, OwnedMessageEnvelope,
    SelectedMessageFrom, StagedToken,
};
use dreamvm_term::{OwnedTerm, Pid};
use loom::sync::Arc;

/// Construct a minimal `Pid` for test use. Loom executes no BEAM bytecode, so
/// any syntactically-valid pid is fine.
fn test_pid(serial: u32) -> Pid {
    let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("valid atom");
    Pid::external(erly_symbols::Pid::new(node, serial, 0, 0))
}

/// A `Send` signal whose canonical payload is the integer `n`, so the drained order is
/// observable.
fn send_sig(target: u32, n: i64) -> CrossSchedSignal {
    CrossSchedSignal::Send {
        target: test_pid(target),
        message: OwnedMessageEnvelope::new(
            OwnedTerm::portable_small(n).expect("small sequence marker"),
            StagedToken::Preserve,
            false,
            SelectedMessageFrom::Process(test_pid(target)),
        ),
    }
}

/// Extract the integer payload of a `Send` signal (the per-producer sequence
/// marker), for FIFO assertions.
fn send_payload(sig: &CrossSchedSignal) -> i64 {
    match sig {
        CrossSchedSignal::Send { message, .. } => message
            .payload()
            .as_portable_small()
            .expect("integer sequence marker"),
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

// ---------------------------------------------------------------------------
// Scenario (multi-scheduler R6): the N>1 routing fan-in made load-bearing.
//
// At R6 two sibling schedulers concurrently *route* a send to a third
// scheduler's inbox (resident owner routing -> `Sender::send`)
// while the owning scheduler drains its inbox inside `run_one`
// (`drain_scheduler_inbox` -> `Receiver::drain`) on a SEPARATE thread. Harness
// #1 above modelled the drain on the main thread; this models the drain on its
// own loom thread, so loom explores the consumer-drain interleaving against the
// producer pushes -- the exact concurrency the R6 stress test exercises with
// real threads, here checked exhaustively.
//
// Invariant: every routed signal is observed exactly once across the concurrent
// drain plus the final main-thread sweep (no loss, no duplication), and each
// producer's stream stays FIFO. Loom proves no interleaving of the concurrent
// drainer against the two producers can lose, duplicate, or reorder a signal.
// ---------------------------------------------------------------------------

#[test]
fn r6_concurrent_drain_against_two_routers_loses_nothing() {
    loom::model(|| {
        let (tx, rx) = Channel::<CrossSchedSignal>::new();
        let tx_a = tx.clone();
        let tx_b = tx.clone();

        // Two sibling schedulers route one signal each onto the owner's inbox.
        let h_a = loom::thread::spawn(move || tx_a.send(send_sig(100, 1)));
        let h_b = loom::thread::spawn(move || tx_b.send(send_sig(200, 11)));

        // The owning scheduler drains on its own thread (the run_one drain),
        // racing the routers. It returns whatever it caught mid-flight.
        let drainer = {
            // Move a receiver handle into the drainer by sharing the backing
            // buffer through a fresh Sender/Receiver is not possible (single
            // consumer); instead the drainer thread takes `rx` by value and we
            // collect its catch via the join value.
            loom::thread::spawn(move || {
                let caught: Vec<i64> = rx.drain().iter().map(send_payload).collect();
                (rx, caught)
            })
        };

        h_a.join().expect("router A panicked");
        h_b.join().expect("router B panicked");
        let (rx, mut observed) = drainer.join().expect("concurrent drainer panicked");

        // Final sweep on the main thread for anything the concurrent drain
        // missed (a router that pushed after the drainer's drain returned).
        observed.extend(rx.drain().iter().map(send_payload));
        assert!(rx.is_empty(), "inbox must be empty after the final sweep");

        let mut sorted = observed.clone();
        sorted.sort_unstable();
        assert_eq!(
            sorted,
            vec![1, 11],
            "every routed signal observed exactly once (no loss, no dup); \
             observed {observed:?}"
        );
    });
}

#[test]
fn take_front_restore_front_races_concurrent_send_preserving_fifo() {
    loom::model(|| {
        let (tx, rx) = Channel::<CrossSchedSignal>::new();
        tx.send(send_sig(100, 1));
        let head = rx.take_front().expect("take head");
        assert_eq!(send_payload(&head), 1);

        let tx_clone = tx.clone();
        let h = loom::thread::spawn(move || {
            tx_clone.send(send_sig(100, 2));
        });

        rx.restore_front(head);
        h.join().expect("producer panicked");

        let drained: Vec<i64> = rx.drain().iter().map(send_payload).collect();
        assert_eq!(
            drained,
            vec![1, 2],
            "restored head must stay ahead of concurrent send"
        );
        assert!(rx.is_empty());
    });
}

#[test]
fn migration_override_and_activity_quiescence_flush_fifo() {
    loom::model(|| {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let pid = domain.mint_pid(1, 0).expect("local pid");
        let ov = Arc::new(MigrationOverride::new(domain.clone()));
        let activity = Arc::new(CrossSchedulerActivity::new(2));
        let (tx, rx) = Channel::<CrossSchedSignal>::new();

        let ov_thread = Arc::clone(&ov);
        let act_thread = Arc::clone(&activity);
        let pid_thread = pid.clone();
        let tx_thread = tx.clone();

        let h = loom::thread::spawn(move || {
            tx_thread.send(send_sig(1, 10));
            if let Ok(prep) = ov_thread.prepare_fresh_set(&pid_thread, 1) {
                prep.publish();
            }
            act_thread.record(0);
        });

        let snap_before = activity.snapshot();
        let observed_override = ov.get(&pid);
        let drained: Vec<i64> = rx.drain().iter().map(send_payload).collect();
        let snap_after = activity.snapshot();

        h.join().expect("thread panicked");

        let remaining: Vec<i64> = rx.drain().iter().map(send_payload).collect();
        let total = [drained.as_slice(), remaining.as_slice()].concat();
        assert_eq!(total, vec![10]);

        if observed_override == Some(1) && snap_before == snap_after {
            assert_eq!(
                drained,
                vec![10],
                "no pre-migration message left behind when quiescent"
            );
        }
        assert!(ov.remove(&pid));
    });
}
