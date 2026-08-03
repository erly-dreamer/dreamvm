//! Loom concurrency tests for [`SocketDeliveryRegistry`].
//!
//! These tests are activated by the `cfg(loom)` flag; they are not compiled
//! or run during a normal `cargo test`. To run:
//!
//! ```text
//! RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources --test loom_socket_delivery
//! ```
//!
//! Loom explores every possible interleaving of `Mutex` lock/unlock operations
//! across the spawned threads, catching invariant violations that stress-testing
//! alone would miss. This complements cargo-fuzz (single-threaded format inputs)
//! and the differential oracle (BEAM-compat). See
//! `docs/stewardship/resilience.md` for the model-checking discipline.
//!
//! # What is tested
//!
//! The critical concurrent scenario for `SocketDeliveryRegistry` is a
//! **concurrent register + drain**: one thread registers a socket and arms it
//! for active-mode delivery while a second thread concurrently calls `drain`.
//! The invariant: after both threads complete, the total number of messages
//! delivered across all `drain` calls must equal the number of messages that
//! were sent *before* a socket was in active mode at drain time. No message
//! should be delivered twice; no armed, active socket should lose a message
//! that was sent before the drain observed a passive state.
//!
//! A second scenario checks that two independent `SocketDeliveryRegistry`
//! instances sharing an `Arc` across threads can have their `drain` and
//! `register` calls interleaved without corrupting the `next_id` counter or
//! delivering a message to the wrong registry.
//!
//! A third scenario (the R6 serving-migration socket-follow proof) models a
//! socket whose controlling process *migrates* between two schedulers while a
//! delivery is pending. The registry is per-VM (shared across the `N` scheduler
//! threads); each scheduler drains only the sockets it currently owns, filtered
//! on physical residency (`drain_where(|owner| table.contains(owner))`). When the
//! owner migrates `V -> T`, `V`'s residency view for the owner goes false and
//! `T`'s goes true, ordered by the migration inbox handoff (V removes the process
//! before T installs it). This harness proves the shared-registry drain stays
//! exactly-once across that ordered ownership flip: the pending socket message is
//! delivered by exactly one scheduler and never lost in the transit window (where
//! neither scheduler owns the process) -- the socket-follow correctness the
//! serving-path steal re-enable depends on.

#![cfg(loom)]

use std::sync::mpsc;

use dreamvm_resources::socket_delivery::{
    self, ActiveMode, SocketDeliveryRegistry, SocketKind, SocketMessage,
};
use dreamvm_term::{Pid, Term, VmIdentityDomain};
use loom::sync::Arc;
use loom::sync::atomic::{AtomicBool, Ordering};

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

/// Construct a minimal `Pid` for test use. The loom model does not execute
/// any BEAM bytecode, so any syntactically-valid pid is fine.
fn test_pid(domain: &VmIdentityDomain, n: u32) -> Pid {
    domain.mint_pid(n, 0).expect("valid local test pid")
}

/// A `Term` that stands in for a socket resource handle.
///
/// `SocketDeliveryRegistry` does not inspect the term; it carries it through
/// to `PendingDelivery::socket_term`. An atom is the cheapest stand-in.
fn dummy_socket_term() -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(b"socket_handle").expect("valid atom"))
}

#[test]
fn off_slot_waker_remains_available_to_loom_builds() {
    loom::model(|| socket_delivery::waker().wake());
}

// ---------------------------------------------------------------------------
// Scenario 1: concurrent register + drain
//
// Thread A: register a socket, arm it active:true, send one message.
// Thread B: call drain() concurrently.
//
// Invariant: the message is delivered exactly once across all drain calls
// (either by thread B or by a subsequent single-threaded drain after join).
// ---------------------------------------------------------------------------

#[test]
fn concurrent_register_and_drain_delivers_exactly_once() {
    loom::model(|| {
        let domain = VmIdentityDomain::new();
        let owner = test_pid(&domain, 1);
        let registry = Arc::new(SocketDeliveryRegistry::new(domain));

        // Pre-arm a channel outside loom threads so the Sender/Receiver are
        // ready before any concurrent access begins.
        let (tx, rx) = mpsc::channel::<SocketMessage>();
        tx.send(SocketMessage::Data(b"hello".to_vec())).unwrap();

        let reg_a = Arc::clone(&registry);
        let reg_b = Arc::clone(&registry);
        let owner_a = owner.clone();

        // Thread A: register + arm the pre-loaded channel.
        let h_a = loom::thread::spawn(move || {
            let id = reg_a
                .register(owner_a.clone(), dummy_socket_term(), SocketKind::Tcp)
                .expect("local owner");
            reg_a.arm(id, ActiveMode::True, owner_a, Some(rx));
        });

        // Thread B: drain -- may race with thread A's register+arm.
        // Under loom, every interleaving of the Mutex operations is explored.
        let h_b = loom::thread::spawn(move || reg_b.drain());

        h_a.join().expect("thread A panicked");
        let drained_by_b = h_b.join().expect("thread B panicked");

        // After both threads complete, drain once more to catch any messages
        // that thread B missed because the arm happened after B's drain.
        let drained_after = registry.drain();

        // Invariant: the message is delivered exactly once in total.
        let total = drained_by_b.len() + drained_after.len();
        assert_eq!(
            total,
            1,
            "message must be delivered exactly once across all drains; \
             got {} from concurrent drain and {} from post-join drain",
            drained_by_b.len(),
            drained_after.len(),
        );
    });
}

// ---------------------------------------------------------------------------
// Scenario 2: concurrent next_id monotonicity
//
// Two threads each register one socket concurrently. The registration ids
// must be distinct (no id is issued twice). This checks that the `next_id`
// counter inside the mutex is not corrupted by concurrent lock/unlock.
// ---------------------------------------------------------------------------

#[test]
fn concurrent_register_yields_distinct_ids() {
    loom::model(|| {
        let domain = VmIdentityDomain::new();
        let owner_a = test_pid(&domain, 10);
        let owner_b = test_pid(&domain, 11);
        let registry = Arc::new(SocketDeliveryRegistry::new(domain));

        let reg_a = Arc::clone(&registry);
        let reg_b = Arc::clone(&registry);

        let h_a = loom::thread::spawn(move || {
            reg_a
                .register(owner_a, dummy_socket_term(), SocketKind::Tcp)
                .expect("local owner")
        });
        let h_b = loom::thread::spawn(move || {
            reg_b
                .register(owner_b, dummy_socket_term(), SocketKind::Ssl)
                .expect("local owner")
        });

        let id_a = h_a.join().expect("thread A panicked");
        let id_b = h_b.join().expect("thread B panicked");

        assert_ne!(id_a, id_b, "concurrent register must yield distinct ids");
    });
}

// ---------------------------------------------------------------------------
// Scenario 3: socket-follow across an owner migration (R6 serving migration)
//
// A socket's controlling process P is armed for active-mode delivery with one
// message pending in its channel. P migrates from scheduler V to scheduler T.
// Production models each scheduler's residency as its OWN process table
// (`table.contains(P)`), read inside `drain_where`; the migration handoff moves
// P out of V's table and into T's, ORDERED by the inbox FIFO (V removes before
// T installs -- `loom_migration.rs` proves that handoff FIFO). We model that
// ordered flip with two residency flags and let the two schedulers' drains race
// the migration:
//
//   MIGRATE thread: v_owns := false; then t_owns := true  (V-remove -> T-install)
//   V-DRAIN thread:  drain_where(|o| o == P && v_owns)
//   T-DRAIN thread:  drain_where(|o| o == P && t_owns)
//   main (settle):   drain_where(|o| o == P)  -- T's next slot after install
//
// Invariant: the message is delivered EXACTLY ONCE across all drains, over every
// interleaving. Three failure modes this rules out:
//   - LOSS: both schedulers skip during the transit window (both flags false)
//     and the message is never redelivered -> the settle drain must still catch
//     the buffered message.
//   - DUPLICATION: V drains it (still owned) AND T drains it after install ->
//     the destructive channel pull must consume it exactly once.
//   - MIS-DELIVERY: V pulls it AFTER ownership moved to T -> V's residency
//     predicate must reject it once v_owns is observed false.
// ---------------------------------------------------------------------------

#[test]
fn socket_delivery_follows_owner_across_migration_residency_flip() {
    loom::model(|| {
        let domain = VmIdentityDomain::new();
        let owner = test_pid(&domain, 1);
        let registry = Arc::new(SocketDeliveryRegistry::new(domain));

        // One message pending on P's armed active-mode channel.
        let (tx, rx) = mpsc::channel::<SocketMessage>();
        tx.send(SocketMessage::Data(b"ping".to_vec())).unwrap();
        let id = registry
            .register(owner.clone(), dummy_socket_term(), SocketKind::Tcp)
            .expect("local owner");
        registry.arm(id, ActiveMode::True, owner.clone(), Some(rx));

        // Residency flags: P starts resident on V; the migration flips it to T.
        // The ordered store (V-remove happens-before T-install) mirrors the
        // migration inbox handoff's FIFO edge (loom_migration.rs #1).
        let v_owns = Arc::new(AtomicBool::new(true));
        let t_owns = Arc::new(AtomicBool::new(false));

        // The migration thread touches only residency (the per-scheduler process
        // tables in production), not the shared socket registry.
        let v_mig = Arc::clone(&v_owns);
        let t_mig = Arc::clone(&t_owns);
        let h_mig = loom::thread::spawn(move || {
            v_mig.store(false, Ordering::Release);
            t_mig.store(true, Ordering::Release);
        });

        let reg_v = Arc::clone(&registry);
        let v_v = Arc::clone(&v_owns);
        let owner_v = owner.clone();
        let h_v = loom::thread::spawn(move || {
            reg_v
                .drain_where(|o| *o == owner_v && v_v.load(Ordering::Acquire))
                .len()
        });

        let reg_t = Arc::clone(&registry);
        let t_t = Arc::clone(&t_owns);
        let owner_t = owner.clone();
        let h_t = loom::thread::spawn(move || {
            reg_t
                .drain_where(|o| *o == owner_t && t_t.load(Ordering::Acquire))
                .len()
        });

        h_mig.join().expect("migration thread panicked");
        let by_v = h_v.join().expect("V drain thread panicked");
        let by_t = h_t.join().expect("T drain thread panicked");

        // T's next slot after install: P is resident on T, so a plain settle
        // drain catches any message that stayed buffered through the transit
        // window (both schedulers skipped it).
        let by_settle = registry.drain_where(|o| *o == owner).len();

        let total = by_v + by_t + by_settle;
        assert_eq!(
            total, 1,
            "socket message must follow the owner across migration and be \
             delivered exactly once; got V={by_v} T={by_t} settle={by_settle}",
        );
    });
}
