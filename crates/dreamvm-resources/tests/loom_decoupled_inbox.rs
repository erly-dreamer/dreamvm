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
//! - **Lost-wakeup / scan-re-arm** (scenario G, #168). A receiver PARKED in a
//!   selective receive (save_ptr at the tail) whose only re-scan trigger is a
//!   cross-scheduler wake, racing a producer stage + wake. Across every
//!   interleaving the staged message is found by the parked receiver's next
//!   wake-driven scan -- never skipped to a later receive. A wake-BEFORE-stage
//!   negative control strands the message, proving the stage-before-wake ordering
//!   (`post_wake`) is load-bearing.
//! - **Status-vs-wakeup TOCTOU** (scenario H, #178+ / serving-flip HOP 7). A
//!   cross-scheduler stage+wake races the OWNER's own park/dispatch status cycle;
//!   the owner applies the wake against its live status via the full
//!   `drain_table_signal_wakeups` match (the `_ => {}` silent-drop arm included).
//!   Across every interleaving the parked receiver ends dispatched and consumes
//!   the reply -- the wake is never swallowed, because wake-application and the
//!   dispatch that sets `Running` are the SAME serial owner thread (the receiver
//!   is `Waiting`, never `Running`, at every wake-apply point). A negative control
//!   FORCES the swallowed `Waiting -> Runnable` flip and loom finds the orphan,
//!   proving the `_ => {}` arm is unreachable for a live wake only because of the
//!   single-owner serialisation.

#![cfg(loom)]

use dreamvm_resources::cross_sched::{Channel, Receiver};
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
// Scenario H model (status-vs-wakeup TOCTOU, #178+): the owner-local scheduling
// status a parked selective-receive owner cycles through, plus one owner slot.
//
// `Status` is a stand-in for the subset of `ProcessStatus` a parked receiver
// visits. The load-bearing fact under test is that this status lives in the
// OWNING scheduler's `ProcessTable` and is only ever read or written by that ONE
// thread -- so the wake-application (`drain_table_signal_wakeups`) reads it
// serially with the dispatch that mutates it, never cross-thread.
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Status {
    /// Parked in a selective receive (wake_eligible).
    Waiting,
    /// Enqueued on the run queue, awaiting dispatch.
    Runnable,
    /// Executing in a dispatch slot.
    Running,
}

/// One owning-scheduler slot, mirroring `run_one`'s ordering EXACTLY:
///
///   drain_scheduler_inbox (the `CrossSchedSignal::Wake` arm: `ingest()` folds
///     the staged reply into the mailbox, then `pending_wakeups.push(target)`)
///   -> drain_table_signal_wakeups (the status `match`, INCLUDING the `_ => {}`
///     silent-drop arm HOP 6 named as the prime suspect)
///   -> dispatch (set `Running`; the process's `loop_rec` `drain_signals`-ingests
///     and runs a selective-receive scan; park `Waiting` on a miss).
///
/// The crucial faithfulness point: `status = Running` is set in the dispatch leg
/// (`run_loop/mod.rs:775`), which runs STRICTLY AFTER the two
/// `drain_table_signal_wakeups` calls (`:504` and `:626`) and after
/// `pool.dequeue`. So this one-thread slot can never observe its own receiver as
/// `Running` at the wake-apply point -- exactly what scenario H proves under
/// every interleaving of the cross-scheduler stage+wake.
///
/// `swallow_waiting_wake` injects the HOP-6 hypothesised defect for the negative
/// control: when `true`, a `Waiting` target is (mis)classified as
/// non-wake-eligible so its wake falls through the `_ => {}` silent-drop arm --
/// the swallowed `Waiting -> Runnable` flip. The real path passes `false` (a
/// `Waiting` target is always `wake_eligible`).
fn owner_slot(
    inbox: &mut DecoupledInbox,
    wake_rx: &Receiver<()>,
    status: &mut Status,
    pending_wake: &mut bool,
    found: &mut bool,
    swallow_waiting_wake: bool,
) {
    // drain_scheduler_inbox: the `CrossSchedSignal::Wake` arm (`drain.rs:1168`).
    // The wake rides the SAME `cross_sched::Channel` (an `Arc<Mutex<Vec<_>>>`) the
    // real per-scheduler inbox uses -- NOT a bare atomic. The channel's
    // Mutex-backed `drain` synchronises-with the sender's `send` (posted AFTER the
    // producer stage), so draining a wake guarantees the stage is visible to the
    // `ingest` below -- exactly the real `post_wake` stage-before-wake edge.
    // Modelling the wake as a bare `AtomicBool` instead is UNfaithful: a
    // reader-side RMW writing `false` before the sender's store leaves loom's
    // relaxed-memory view stale (a bare-RMW artifact this channel model avoids,
    // and which the real VM never exhibits because the wake is a queued signal).
    let woke = !wake_rx.drain().is_empty();
    if woke {
        inbox.ingest(); // fold the staged reply into the mailbox
        *pending_wake = true; // pending_wakeups.push(target)
    }
    // drain_table_signal_wakeups: apply the pending wake against the LIVE status
    // (`drain.rs:103-190`), reproducing the match arms verbatim.
    if std::mem::take(pending_wake) {
        match *status {
            // wake_eligible (`Waiting`): flip `Waiting -> Runnable` + enqueue.
            Status::Waiting if !swallow_waiting_wake => *status = Status::Runnable,
            // Category-A producer already flipped: enqueue only (a no-op on the
            // status here; the process is already headed for dispatch).
            Status::Runnable => {}
            // The `_ => {}` silent-drop arm: `Running` (already in a slot, will
            // drain at its next LoopRec) OR a non-wake_eligible parked state. In
            // the real single-owner path a parked receiver is never `Running`
            // here; the defect injection above routes a `Waiting` target here to
            // give the negative control teeth.
            _ => {}
        }
    }
    // dispatch (`run_one` `pool.dequeue` + `status = Running`): only a `Runnable`
    // process runs a slot.
    if *status == Status::Runnable {
        *status = Status::Running;
        inbox.ingest(); // loop_rec: drain_signals ingests before the scan
        if inbox.try_receive(|p, s| (p, s) == (1, 1)).is_some() {
            *found = true; // consumed -- the reply is matched out
        } else {
            *status = Status::Waiting; // park on miss
        }
    }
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

// ---------------------------------------------------------------------------
// Scenario G: the LOST-WAKEUP / scan-re-arm race (#168). A receiver PARKED in a
// selective receive (save_ptr at the mailbox tail) whose ONLY re-scan trigger is
// a cross-scheduler WAKE, racing a concurrent producer stage + wake.
//
// Scenarios A-F prove the fold's ORDER (FIFO / no-loss / arrival position). None
// of them model the receive-WAKEUP interleaving: they always finish with an
// UNCONDITIONAL final `ingest()` + scan, which masks a lost wakeup (the message
// is found because the harness rescans regardless, not because a wake drove it).
//
// The #168 defect surfaced under +S4 steal-on serving as a `gen_server:call`
// reply correctly delivered to the owner's mailbox (at `save_ptr == tail`, once)
// yet SKIPPED by the owner's selective-receive scan and only seen ~27ms later in
// `handle_info` (`docs/perf/experiments/serving-multisched-stall.md`
// "ROOT-CAUSE CORRECTION"). The hypothesised mechanism is an INGEST-vs-WAKE
// ordering hole: a parked receiver re-scans ONLY when a wake re-enters its
// scheduler slot, so if a staged message's wake is dropped (or published before
// the stage is visible), the parked scan never re-runs and the message is
// orphaned until an unrelated later wake.
//
// This models that path faithfully against the REAL delivery ordering DREAM uses:
//
//   - The sender STAGES into the migration-stable producer, then POSTS the wake
//     (`ProcessTable::deliver_cross_sched_via_producer` -> `post_wake`: the
//     stage-BEFORE-wake ordering, `Release` on the wake).
//   - The owning scheduler, at each slot's top-of-loop, DRAINS the wake and
//     `ingest()`s (`run_loop::drain` `CrossSchedSignal::Wake` arm: `table.ingest`
//     + `pending_wakeups`), then the process's `loop_rec` `ingest()`s again
//     (`drain_signals`, the universal pre-observation hook) and scans.
//   - A no-match scan PARKS (`DispatchStep::Wait`). The parked process re-runs a
//     slot ONLY when a wake is pending for it -- there is NO unconditional
//     re-scan (that is the whole point of parking).
//
// The invariant loom proves across every interleaving: a message that is staged
// and woken is ALWAYS found by the parked receiver's next wake-driven scan --
// never skipped to a later receive. The negative control below removes the
// stage-before-wake ordering and loom finds the exact interleaving that strands
// the message, proving the harness has teeth and the ordering is load-bearing.
// ---------------------------------------------------------------------------

#[test]
fn parked_receive_always_rescans_staged_message_on_wake() {
    use loom::sync::Arc;
    use loom::sync::atomic::{AtomicBool, Ordering};

    loom::model(|| {
        let mut inbox = DecoupledInbox::new();
        let producer = inbox.producer();
        // The Wake hint the owning scheduler drains at its slot top-of-loop.
        // Set by the sender AFTER the stage (post_wake's stage-before-wake).
        let wake = Arc::new(AtomicBool::new(false));

        let wake_w = Arc::clone(&wake);
        let sender = loom::thread::spawn(move || {
            producer.push_message(1, 1); // stage into the migration-stable producer
            wake_w.store(true, Ordering::Release); // post the wake AFTER the stage
        });

        let matches = |p: u32, s: u32| (p, s) == (1, 1);
        let mut found = false;

        // --- Slot 1 (mid-flight): the receiver's scheduler runs one slot. ---
        // Top-of-loop: drain the wake -> ingest (the drain.rs `Wake` arm).
        if wake.swap(false, Ordering::AcqRel) {
            inbox.ingest();
        }
        // The process's `loop_rec`: `drain_signals` ingests again (idempotent),
        // then scans. A no-match here PARKS -- no unconditional re-scan follows.
        inbox.ingest();
        if inbox.try_receive(matches).is_some() {
            found = true;
        }

        sender.join().expect("sender panicked");

        // --- The scheduler's guaranteed re-entry on the POSTED wake. ---
        // A parked receiver is re-run EXACTLY when a wake was posted for it (the
        // wake_eligible + pending_wakeups path). GATED on a pending wake: if the
        // sender's wake was lost, the parked scan never re-runs and `found` stays
        // false -- which is precisely the #168 orphaned-reply failure this asserts
        // against. Staging-before-wake guarantees the wake is still pending here.
        if !found && wake.swap(false, Ordering::AcqRel) {
            inbox.ingest();
            if inbox.try_receive(matches).is_some() {
                found = true;
            }
        }

        assert!(
            found,
            "a staged + woken message must be found by the parked receiver's next \
             wake-driven scan -- never skipped to a later receive (the #168 \
             lost-wakeup / scan-re-arm defect)",
        );
    });
}

// Negative control for scenario G: REVERSE the delivery ordering to wake-BEFORE-
// stage. Loom then finds the interleaving where the scheduler drains the wake and
// ingests an EMPTY producer, scans (miss), parks, and only THEN is the message
// staged -- with no surviving wake to re-run the parked scan. The message is
// stranded and the assertion fires. This documents that the stage-before-wake
// ordering (`post_wake` posting the wake AFTER the producer stage) is load-
// bearing, not incidental -- exactly the property the #168 fix must preserve.
//
// `#[should_panic]`: loom explores the losing interleaving and the same
// `found` assertion inside fails, so the model panics as expected.
#[test]
#[should_panic(expected = "lost-wakeup")]
fn wake_before_stage_strands_parked_receiver_negative_control() {
    use loom::sync::Arc;
    use loom::sync::atomic::{AtomicBool, Ordering};

    loom::model(|| {
        let mut inbox = DecoupledInbox::new();
        let producer = inbox.producer();
        let wake = Arc::new(AtomicBool::new(false));

        let wake_w = Arc::clone(&wake);
        let sender = loom::thread::spawn(move || {
            // DEFECTIVE ORDERING: post the wake BEFORE the stage is visible.
            wake_w.store(true, Ordering::Release);
            producer.push_message(1, 1);
        });

        let matches = |p: u32, s: u32| (p, s) == (1, 1);
        let mut found = false;

        if wake.swap(false, Ordering::AcqRel) {
            inbox.ingest();
        }
        inbox.ingest();
        if inbox.try_receive(matches).is_some() {
            found = true;
        }

        sender.join().expect("sender panicked");

        if !found && wake.swap(false, Ordering::AcqRel) {
            inbox.ingest();
            if inbox.try_receive(matches).is_some() {
                found = true;
            }
        }

        assert!(
            found,
            "lost-wakeup: wake-before-stage strands the message (negative control)",
        );
    });
}

// ---------------------------------------------------------------------------
// Scenario H (#178+, serving-flip HOP 7): the STATUS-vs-WAKEUP TOCTOU.
//
// HOP 6 narrowed the ~1/36k serving orphan to ONE remaining suspect: the
// `_ => {}` silent-drop arm of `drain_table_signal_wakeups`, which drops a wake
// for a target that is `Running` / not `wake_eligible` when the wake is applied.
// The hypothesis (only reachable under genuine multi-thread timing): a
// cross-scheduler ingest lands the reply in the mailbox while the owner's
// `Waiting -> Runnable` flip is SWALLOWED against a transiently-non-`Waiting`
// view, so the wake hits `_ => {}` and the reply sits unwoken until an unrelated
// later event (the `handle_info` orphan).
//
// This models the real mechanism EXACTLY: a cross-scheduler sender (thread A)
// stages the reply into the migration-stable producer and posts the payload-free
// `Wake` AFTER the stage (`post_wake`, stage-before-wake, `Release`); the OWNING
// scheduler (main thread) runs bounded slots, each of which drains the wake
// (`ingest` + `pending_wakeups.push`), applies it against the live status (the
// full `drain_table_signal_wakeups` match, `_ => {}` arm included), and
// dispatches. Loom explores every interleaving of thread A's stage+wake against
// the owner's slot boundaries.
//
// The invariant proved: whenever the reply is staged and a wake is posted, the
// parked receiver ALWAYS ends up dispatched and consumes it -- the wake is never
// swallowed. This holds because the wake-application and the dispatch that sets
// `Running` are the SAME serial owner thread (`run_one`: the two
// `drain_table_signal_wakeups` calls run before `pool.dequeue`/`status = Running`
// and after the dispatch-result handler has already returned the receiver to
// `Waiting`), so the receiver is `Waiting` -- never `Running` -- at every
// wake-apply point. The negative control below FORCES the swallowed flip and
// loom finds the orphan, proving the harness has teeth and the `Waiting`
// classification is load-bearing.
// ---------------------------------------------------------------------------

#[test]
fn status_vs_wakeup_owner_applies_wake_serially_never_orphans() {
    loom::model(|| {
        let mut inbox = DecoupledInbox::new();
        let producer = inbox.producer();
        // The payload-free Wake hint rides the per-scheduler inbox channel (the
        // real transport). The sender posts it AFTER the producer stage
        // (`post_wake`: stage-before-wake), so draining the wake guarantees the
        // stage is visible to the owner's `ingest`.
        let (wake_tx, wake_rx) = Channel::<()>::new();

        let sender = loom::thread::spawn(move || {
            producer.push_message(1, 1); // stage the reply into the producer
            wake_tx.send(()); // post the wake AFTER the stage
        });

        // The receiver is PARKED in a selective receive for (1,1): status
        // `Waiting`, no pending wake, not yet found.
        let mut status = Status::Waiting;
        let mut pending_wake = false;
        let mut found = false;

        // Slot 1 races the sender: the wake may or may not be visible yet.
        owner_slot(
            &mut inbox,
            &wake_rx,
            &mut status,
            &mut pending_wake,
            &mut found,
            false,
        );
        sender.join().expect("sender panicked");
        // Two settle slots: the guaranteed post-wake slot (which flips
        // `Waiting -> Runnable` and dispatches within the same slot) plus one more
        // so any wake that flipped status in a prior slot gets its dispatch.
        owner_slot(
            &mut inbox,
            &wake_rx,
            &mut status,
            &mut pending_wake,
            &mut found,
            false,
        );
        owner_slot(
            &mut inbox,
            &wake_rx,
            &mut status,
            &mut pending_wake,
            &mut found,
            false,
        );

        assert!(
            found,
            "a staged reply + posted wake must always dispatch the parked receiver \
             and be consumed -- the status-vs-wakeup TOCTOU never swallows the flip \
             on the serial owner (the `_ => {{}}` arm is unreachable for a live wake)",
        );
    });
}

// Negative control for scenario H: FORCE the exact swallowed flip HOP 6
// hypothesised -- a wake for the parked (`Waiting`) receiver is routed through
// the `_ => {}` silent-drop arm (`swallow_waiting_wake = true`) instead of
// flipping `Waiting -> Runnable`. The parked scan never re-arms, so the staged
// reply is orphaned across every interleaving and the `found` assertion fires.
//
// This proves two things: (1) the harness has teeth -- it detects a swallowed
// wake at the `_ => {}` arm; (2) the `Waiting` classification exercised by
// scenario H is load-bearing, not incidental. In the REAL VM this swallow is
// architecturally precluded: a parked receiver is `Waiting` (wake_eligible) at
// the wake-apply point, never routed to `_ => {}` -- which is exactly the
// property scenario H establishes.
//
// `#[should_panic]`: loom explores the interleavings and the `found` assertion
// fails on all of them (the wake is always swallowed), so the model panics.
#[test]
#[should_panic(expected = "orphaned")]
fn status_vs_wakeup_swallowed_flip_orphans_parked_receiver_negative_control() {
    loom::model(|| {
        let mut inbox = DecoupledInbox::new();
        let producer = inbox.producer();
        let (wake_tx, wake_rx) = Channel::<()>::new();

        let sender = loom::thread::spawn(move || {
            producer.push_message(1, 1);
            wake_tx.send(());
        });

        let mut status = Status::Waiting;
        let mut pending_wake = false;
        let mut found = false;

        // swallow_waiting_wake = true: the `Waiting` receiver's wake falls through
        // the `_ => {}` silent-drop arm -- the swallowed `Waiting -> Runnable`
        // flip. Status stays `Waiting`, dispatch never runs, the reply orphans.
        owner_slot(
            &mut inbox,
            &wake_rx,
            &mut status,
            &mut pending_wake,
            &mut found,
            true,
        );
        sender.join().expect("sender panicked");
        owner_slot(
            &mut inbox,
            &wake_rx,
            &mut status,
            &mut pending_wake,
            &mut found,
            true,
        );
        owner_slot(
            &mut inbox,
            &wake_rx,
            &mut status,
            &mut pending_wake,
            &mut found,
            true,
        );

        assert!(
            found,
            "orphaned: a swallowed Waiting->Runnable flip (the `_ => {{}}` arm) \
             strands the staged reply (negative control)",
        );
    });
}
