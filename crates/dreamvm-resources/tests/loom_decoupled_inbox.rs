//! Loom harness #1 (decoupled-delivery): the outer/inner `Inbox` split's
//! `ingest()` under CONCURRENT ENQUEUE (ADR 0022 risk-retirement).
//!
//! Activated by `cfg(loom)`; not compiled or run during a normal `cargo test`.
//! To run:
//!
//! ```text
//! RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources \
//!   --test loom_decoupled_inbox --release
//! ```
//!
//! # The risk this retires
//!
//! ADR 0022 makes each process's `Inbox` the single delivery point: an OUTER
//! `Arc<Mutex<Vec<Entry>>>` producer end folded into the existing INNER
//! arrival-ordered deque by [`DecoupledInbox::ingest`] before each receive scan.
//! The scoping lane (`docs/design/decoupled-delivery-plan.md`, Q6) named the ONE
//! riskiest unknown:
//!
//! > `ingest()` must preserve the in-place signal->message arrival fold + the
//! > `save_ptr` selective-receive invariants UNDER CONCURRENT ENQUEUE.
//!
//! Today messages and signals share ONE arrival-ordered deque and the `save_ptr`
//! arithmetic is tuned around in-place signal removal/conversion. Splitting the
//! producer out is correct ONLY if `ingest()` appends the outer buffer to the
//! inner tail in arrival order before each scan, AND a kill still preempts via
//! the high-priority lane.
//!
//! # What loom proves here
//!
//! Loom exhaustively explores every interleaving of N concurrent producer
//! threads (pushing onto the shared outer buffer) against a single consumer
//! that, on the main thread, runs `ingest()` then a selective-receive scan
//! (save_ptr advance + a mid-queue match removal). Across EVERY interleaving:
//!
//! - **No loss / no duplication.** Every pushed message is delivered exactly
//!   once across the consumer's ingest+receive cycles plus a final drain.
//! - **Per-sender FIFO.** Each producer's stream stays in push order in the
//!   inner deque after ingest, regardless of how the outer pushes interleaved.
//! - **save_ptr selective-receive invariant.** A message a selective receive
//!   targets is found exactly once; a message skipped by a miss-scan stays for a
//!   later receive at its arrival position (a parked save_ptr + a later ingest
//!   never strands a message).
//! - **In-place fold.** A signal that arrives interleaved with messages folds to
//!   a message AT ITS ARRIVAL POSITION after ingest, never the tail.
//! - **Kill preemption.** A direct kill pushed concurrently routes to the
//!   high-priority lane at ingest and drains before queued messages/signals.
//! - **Dual-path no-loss/no-dup** (scenario D). A cross-scheduler producer stage
//!   racing a same-scheduler direct push into one inbox delivers both exactly
//!   once across every interleaving.
//! - **Per-sender FIFO across a co-residency-flip migration** (scenario E, the
//!   ADR-0014 loom-DoD #6 harness in the decoupled model). A sender that reached
//!   the receiver cross-scheduler (staged) then migrated co-resident keeps its
//!   send order IFF the resident path ingests before the direct push -- the
//!   single-visibility-point mechanism `ProcessTable::deliver_to_local_pid_routed`
//!   now enforces. A negative control pins the reorder the fold closes.
//! - **Mixed message+signal FIFO across the flip** (scenario F). A staged message
//!   followed by a resident signal push (link-EXIT / monitor-DOWN / exit BIF)
//!   stays ordered [message, signal] with the fold -- the signal-vs-message fold
//!   order at ingest, which the local signal sites now honour.

#![cfg(loom)]

use dreamvm_resources::decoupled_inbox::{DecoupledInbox, Entry, SigKind};

/// The `(producer, seq)` marker of a message entry, for FIFO/order assertions.
fn mark(entry: &Entry) -> (u32, u32) {
    match entry {
        Entry::Message { producer, seq } => (*producer, *seq),
        Entry::Signal { .. } => panic!("expected a Message entry, got a Signal"),
    }
}

/// The subsequence of a producer's markers in observed order.
fn stream_of(observed: &[(u32, u32)], producer: u32) -> Vec<u32> {
    observed
        .iter()
        .filter(|(p, _)| *p == producer)
        .map(|(_, s)| *s)
        .collect()
}

// ---------------------------------------------------------------------------
// Scenario A: concurrent enqueue + ingest + selective receive.
//
// Two producers push two messages each onto the outer buffer concurrently:
//   P1: (1,1), (1,2)   P2: (2,1), (2,2)
// The consumer (main thread) runs a mid-flight cycle that races the producers:
// ingest(), then a selective receive TARGETING (2,1) -- a mid-queue match
// removal that resets save_ptr -- then after join a final ingest, a second
// attempt at (2,1) (in case it was not yet visible mid-flight), and a drain.
//
// Invariants (every interleaving):
//   - (2,1) is consumed EXACTLY ONCE (mid-flight or post-join, never both,
//     never neither).
//   - The remaining messages are exactly {(1,1),(1,2),(2,2)} -- no loss/dup.
//   - Per-producer FIFO: P1 remains [1,2]; P2 remains [2] (its seq 1 consumed).
// ---------------------------------------------------------------------------

#[test]
fn concurrent_enqueue_preserves_fifo_and_save_ptr_selective_receive() {
    loom::model(|| {
        let mut inbox = DecoupledInbox::new();
        let p1 = inbox.producer();
        let p2 = inbox.producer();

        let h1 = loom::thread::spawn(move || {
            p1.push_message(1, 1);
            p1.push_message(1, 2);
        });
        let h2 = loom::thread::spawn(move || {
            p2.push_message(2, 1);
            p2.push_message(2, 2);
        });

        // Mid-flight cycle: races the producers. ingest() folds whatever has
        // landed; the selective receive targets (2,1) wherever it sits.
        inbox.ingest();
        let mut consumed_21 = inbox.try_receive(|p, s| (p, s) == (2, 1)).is_some();

        h1.join().expect("producer 1 panicked");
        h2.join().expect("producer 2 panicked");

        // Final cycle: catch stragglers, then the second attempt at (2,1) for
        // the interleavings where it had not landed mid-flight.
        inbox.ingest();
        if !consumed_21 {
            consumed_21 = inbox.try_receive(|p, s| (p, s) == (2, 1)).is_some();
        }

        assert!(
            consumed_21,
            "the selective receive must find (2,1) exactly once across the cycles",
        );

        let observed: Vec<(u32, u32)> = inbox.drain_messages().iter().map(mark).collect();

        // No loss / no duplication: exactly the three un-consumed messages.
        let mut sorted = observed.clone();
        sorted.sort_unstable();
        assert_eq!(
            sorted,
            vec![(1, 1), (1, 2), (2, 2)],
            "every message delivered exactly once (no loss, no dup); observed {observed:?}",
        );

        // Per-producer FIFO survives the outer->inner ingest under every
        // interleaving: P1 in push order, P2's surviving message in push order.
        assert_eq!(
            stream_of(&observed, 1),
            vec![1, 2],
            "producer 1 FIFO order; observed {observed:?}",
        );
        assert_eq!(
            stream_of(&observed, 2),
            vec![2],
            "producer 2 FIFO order (seq 1 selectively consumed); observed {observed:?}",
        );
    });
}

// ---------------------------------------------------------------------------
// Scenario B: the in-place signal->message fold under concurrent enqueue.
//
// Producer P1 pushes, IN PROGRAM ORDER, [msg(1,1), SIG(normal), msg(1,2)].
// Producer P2 concurrently pushes [msg(2,1)] -- it may interleave anywhere in
// the outer buffer. The consumer ingests everything, drains the one signal via
// take_next_queued_signal, and folds it in place to msg(9,9).
//
// Invariant: regardless of where P2's message interleaved, the converted
// message (9,9) sits at the signal's ARRIVAL POSITION -- strictly between P1's
// (1,1) and (1,2). The fold is `*next_sig = msg` (insert at the take index),
// so P1's relative order is [1.1, 9.9, 1.2] in the final message stream.
// ---------------------------------------------------------------------------

#[test]
fn concurrent_enqueue_preserves_in_place_fold_arrival_position() {
    loom::model(|| {
        let mut inbox = DecoupledInbox::new();
        let p1 = inbox.producer();
        let p2 = inbox.producer();

        let h1 = loom::thread::spawn(move || {
            p1.push_message(1, 1);
            p1.push_signal(1, 0, SigKind::Normal);
            p1.push_message(1, 2);
        });
        let h2 = loom::thread::spawn(move || {
            p2.push_message(2, 1);
        });

        h1.join().expect("producer 1 panicked");
        h2.join().expect("producer 2 panicked");

        // Single ingest after the producers quiesce: the inner deque now holds
        // P1's [1.1, SIG, 1.2] in program order with P2's 2.1 interleaved
        // somewhere (its exact slot is what loom varies via the outer pushes).
        inbox.ingest();
        let (i, _sig) = inbox
            .take_next_queued_signal()
            .expect("the queued signal must be present after ingest");
        inbox.convert_signal_in_place(i, 9, 9);

        let observed: Vec<(u32, u32)> = inbox.drain_messages().iter().map(mark).collect();

        // No loss/dup: all four messages present (the fold added the converted).
        let mut sorted = observed.clone();
        sorted.sort_unstable();
        assert_eq!(
            sorted,
            vec![(1, 1), (1, 2), (2, 1), (9, 9)],
            "fold preserves the full message set; observed {observed:?}",
        );

        // The fold's arrival-position invariant: P1's stream, with the converted
        // (9,9) standing in for the signal at its arrival slot, is [1, 9, 2]
        // (using seq 9 as the converted marker's seq). This is the load-bearing
        // assertion -- the converted message is NOT at the tail.
        let p1_with_fold: Vec<u32> = observed
            .iter()
            .filter(|(p, _)| *p == 1 || *p == 9)
            .map(|(_, s)| *s)
            .collect();
        assert_eq!(
            p1_with_fold,
            vec![1, 9, 2],
            "converted message holds the signal's arrival position (between 1.1 and 1.2), \
             not the tail; observed {observed:?}",
        );
    });
}

// ---------------------------------------------------------------------------
// Scenario C: a direct kill pushed concurrently preempts at ingest.
//
// P1 pushes [msg(1,1), msg(1,2)]; P2 concurrently pushes a single direct KILL.
// The consumer ingests both streams. Whatever the interleaving, the kill must
// route to the high-priority lane (drained before any arrival-deque entry) and
// the two messages survive in FIFO order in the arrival deque.
// ---------------------------------------------------------------------------

#[test]
fn concurrent_kill_routes_to_high_prio_and_preempts() {
    loom::model(|| {
        let mut inbox = DecoupledInbox::new();
        let p1 = inbox.producer();
        let p2 = inbox.producer();

        let h1 = loom::thread::spawn(move || {
            p1.push_message(1, 1);
            p1.push_message(1, 2);
        });
        let h2 = loom::thread::spawn(move || {
            p2.push_signal(2, 0, SigKind::Kill);
        });

        h1.join().expect("producer 1 panicked");
        h2.join().expect("producer 2 panicked");

        inbox.ingest();

        // The kill drains first via the high-priority lane, never as an
        // arrival-deque entry.
        assert!(
            matches!(
                inbox.pop_high_prio_signal(),
                Some(Entry::Signal {
                    kind: SigKind::Kill,
                    ..
                })
            ),
            "the concurrently-pushed kill must land in the high-priority lane",
        );
        assert!(
            inbox.pop_high_prio_signal().is_none(),
            "exactly one kill, no duplication",
        );

        // The two messages survive in FIFO order.
        let observed: Vec<(u32, u32)> = inbox.drain_messages().iter().map(mark).collect();
        assert_eq!(
            observed,
            vec![(1, 1), (1, 2)],
            "messages survive the kill preemption in FIFO order; observed {observed:?}",
        );
    });
}

// ---------------------------------------------------------------------------
// Scenario D: the dual-path hazard -- a cross-scheduler producer stage racing a
// same-scheduler direct push into the SAME inbox, with the consumer ingesting
// mid-flight. This is the interleaving space the ADR-0022 B.3 refinement names
// as correctness-critical ("no second delivery path" applies to same-scheduler
// sends too): the resident `&mut` direct push (`push_message_direct`) and the
// producer stage are two delivery paths into one inbox.
//
// Here the two messages come from DIFFERENT senders (producer sender 9, resident
// sender 1), so their mutual order is unconstrained -- the property under test is
// NO LOSS / NO DUPLICATION across every interleaving of the producer push vs. the
// consumer's ingest + direct push. (Same-sender FIFO across the flip is scenario
// E, which needs the migration happens-before edge.)
// ---------------------------------------------------------------------------

#[test]
fn dual_path_stage_races_direct_push_no_loss_no_dup() {
    loom::model(|| {
        let mut inbox = DecoupledInbox::new();
        let producer = inbox.producer();

        // A cross-scheduler sender stages one message concurrently.
        let staged = loom::thread::spawn(move || {
            producer.push_message(9, 1);
        });

        // The consumer (owning scheduler), mid-flight: ingest whatever has landed,
        // then a resident same-scheduler direct push. Races the stage above.
        inbox.ingest();
        inbox.push_message_direct(1, 1);

        staged.join().expect("staging producer panicked");

        // Final ingest catches the stage if it landed after the mid-flight ingest.
        inbox.ingest();

        let observed: Vec<(u32, u32)> = inbox.drain_messages().iter().map(mark).collect();
        let mut sorted = observed.clone();
        sorted.sort_unstable();
        assert_eq!(
            sorted,
            vec![(1, 1), (9, 1)],
            "both the staged and the direct-pushed message are delivered exactly \
             once across every interleaving (no loss, no dup); observed {observed:?}",
        );
    });
}

// ---------------------------------------------------------------------------
// Scenario E: per-sender FIFO across a CO-RESIDENCY-FLIP migration (the ADR-0014
// loom-DoD #6 harness, in the decoupled-delivery model). This is the mechanism
// the production fix (`ProcessTable::deliver_to_local_pid_routed`'s
// ingest-before-push) closes.
//
// One sender S sends msg1 then msg2 to receiver R. Between them, S migrates onto
// R's scheduler (cross-scheduler -> co-resident):
//   - msg1 is sent CROSS-SCHEDULER  -> staged into R's producer (un-ingested).
//   - S migrates onto R's scheduler  -> the migration handoff is a happens-before
//     edge: it completes AFTER msg1 was staged and BEFORE msg2 is sent.
//   - msg2 is sent SAME-SCHEDULER   -> a resident direct push into R's inbox.
//
// The migration edge is modelled by a release/acquire `ready` flag: the
// pre-migration sender thread stages msg1 then publishes `ready`; the consumer
// (co-resident) thread spin-acquires `ready` before touching R -- so when it
// runs, msg1 is guaranteed already staged (exactly what "the migration installed
// S here, after msg1" means).
//
// THE FIX under test: the resident path ingests the producer BEFORE the direct
// push, so msg1 folds ahead of msg2. Assert R observes S's stream as [1, 2]
// under every interleaving of the consumer's work vs. the (already-ordered)
// staging thread.
// ---------------------------------------------------------------------------

#[test]
fn coresidency_flip_ingest_before_push_preserves_sender_fifo() {
    use loom::sync::Arc;
    use loom::sync::atomic::{AtomicBool, Ordering};

    loom::model(|| {
        let mut inbox = DecoupledInbox::new();
        let producer = inbox.producer();
        let ready = Arc::new(AtomicBool::new(false));

        // The pre-migration sender (on the victim scheduler): stage msg1 (sender
        // S = 1, seq 1) cross-scheduler, then publish the migration handoff.
        let ready_w = Arc::clone(&ready);
        let pre_migration = loom::thread::spawn(move || {
            producer.push_message(1, 1);
            ready_w.store(true, Ordering::Release); // migration installs on R's sched
        });

        // The consumer (R's scheduler), now co-resident with S post-migration:
        // wait for the migration handoff, THEN send msg2 same-scheduler. The FIX:
        // ingest the producer before the resident direct push.
        while !ready.load(Ordering::Acquire) {
            loom::thread::yield_now();
        }
        inbox.ingest(); // <-- the single-visibility-point fold (the fix)
        inbox.push_message_direct(1, 2); // msg2, resident direct push

        pre_migration.join().expect("pre-migration sender panicked");

        // A final ingest is a no-op here (nothing left staged), mirroring R's next
        // receive scan.
        inbox.ingest();

        let s_stream = stream_of(
            &inbox.drain_messages().iter().map(mark).collect::<Vec<_>>(),
            1,
        );
        assert_eq!(
            s_stream,
            vec![1, 2],
            "per-sender FIFO survives the cross->co-resident migration flip: the \
             staged msg1 folds ahead of the direct-pushed msg2 (never [2, 1])",
        );
    });
}

// Negative control for scenario E: the SAME co-residency flip WITHOUT the
// ingest-before-push fold reorders the sender's stream to [2, 1]. This documents
// why the fold is load-bearing -- it is the exact defect
// `deliver_to_local_pid_routed` had before the fix (a resident direct push that
// lands ahead of an earlier, still-staged cross-scheduler send). Kept as a proof
// the harness has teeth, not as a supported behaviour.
#[test]
fn coresidency_flip_without_fold_reorders_sender_stream() {
    use loom::sync::Arc;
    use loom::sync::atomic::{AtomicBool, Ordering};

    loom::model(|| {
        let mut inbox = DecoupledInbox::new();
        let producer = inbox.producer();
        let ready = Arc::new(AtomicBool::new(false));

        let ready_w = Arc::clone(&ready);
        let pre_migration = loom::thread::spawn(move || {
            producer.push_message(1, 1); // msg1 staged cross-scheduler
            ready_w.store(true, Ordering::Release);
        });

        while !ready.load(Ordering::Acquire) {
            loom::thread::yield_now();
        }
        // NO ingest-before-push (the pre-fix defect): the resident direct push of
        // msg2 lands while msg1 is still staged.
        inbox.push_message_direct(1, 2);
        pre_migration.join().expect("pre-migration sender panicked");
        inbox.ingest(); // folds the still-staged msg1 -- now BEHIND msg2.

        let s_stream = stream_of(
            &inbox.drain_messages().iter().map(mark).collect::<Vec<_>>(),
            1,
        );
        assert_eq!(
            s_stream,
            vec![2, 1],
            "without the fold, the resident direct push reorders S's stream to \
             [2, 1] -- the defect the ingest-before-push fix closes",
        );
    });
}

// ---------------------------------------------------------------------------
// Scenario F: MIXED message+signal FIFO across a co-residency-flip migration.
// This is the signal-path counterpart of scenario E and covers the prior
// dead-end the lead wanted nailed: the signal-vs-message fold order at ingest.
//
// A sender S sends a MESSAGE to receiver R cross-scheduler (staged), then
// migrates co-resident and delivers a SIGNAL to R (a link-EXIT / monitor-DOWN /
// exit-BIF signal -- the local push_signal sites). BEAM keeps a sender's
// messages AND signals in ONE per-sender arrival-ordered stream, so R must
// observe [message, signal]. The fix ingests the producer before the resident
// signal push, so the staged message lands ahead of the signal in the single
// arrival-ordered deque (push_signal appends a non-kill signal to the same tail
// messages use).
//
// The migration happens-before edge (msg staged BEFORE the migration installs S
// here, BEFORE the signal push) is modelled by the same release/acquire `ready`
// flag as scenario E; loom explores the drain interleavings.
// ---------------------------------------------------------------------------

#[test]
fn coresidency_flip_mixed_message_then_signal_stays_ordered() {
    use loom::sync::Arc;
    use loom::sync::atomic::{AtomicBool, Ordering};

    loom::model(|| {
        let mut inbox = DecoupledInbox::new();
        let producer = inbox.producer();
        let ready = Arc::new(AtomicBool::new(false));

        // Pre-migration sender: stage the MESSAGE (S = 1, seq 1) cross-scheduler,
        // then publish the migration handoff.
        let ready_w = Arc::clone(&ready);
        let pre_migration = loom::thread::spawn(move || {
            producer.push_message(1, 1);
            ready_w.store(true, Ordering::Release);
        });

        // Co-resident consumer: wait for the migration handoff, then the FIX --
        // ingest the producer BEFORE the resident SIGNAL push.
        while !ready.load(Ordering::Acquire) {
            loom::thread::yield_now();
        }
        inbox.ingest(); // <-- fold the staged message first
        inbox.push_signal_direct(1, 2, SigKind::Normal); // the resident signal

        pre_migration.join().expect("pre-migration sender panicked");
        inbox.ingest(); // no-op straggler sweep

        assert_eq!(
            inbox.entry_stream(),
            vec![('m', 1, 1), ('s', 1, 2)],
            "S's message stays ahead of its later signal across the co-residency \
             flip -- the mixed message/signal per-sender FIFO invariant",
        );
    });
}
