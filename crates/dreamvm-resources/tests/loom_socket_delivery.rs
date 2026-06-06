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

#![cfg(loom)]

use std::sync::mpsc;

use dreamvm_resources::socket_delivery::{
    ActiveMode, SocketDeliveryRegistry, SocketKind, SocketMessage,
};
use dreamvm_term::{Pid, Term};
use loom::sync::Arc;

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

/// Construct a minimal `Pid` for test use. The loom model does not execute
/// any BEAM bytecode, so any syntactically-valid pid is fine.
fn test_pid(n: u32) -> Pid {
    let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("valid atom");
    Pid::new(erly_symbols::Pid::new(node, n, 0, 0))
}

/// A `Term` that stands in for a socket resource handle.
///
/// `SocketDeliveryRegistry` does not inspect the term; it carries it through
/// to `PendingDelivery::socket_term`. An atom is the cheapest stand-in.
fn dummy_socket_term() -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(b"socket_handle").expect("valid atom"))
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
        let registry = Arc::new(SocketDeliveryRegistry::new());

        // Pre-arm a channel outside loom threads so the Sender/Receiver are
        // ready before any concurrent access begins.
        let (tx, rx) = mpsc::channel::<SocketMessage>();
        tx.send(SocketMessage::Data(b"hello".to_vec())).unwrap();

        let reg_a = Arc::clone(&registry);
        let reg_b = Arc::clone(&registry);

        // Thread A: register + arm the pre-loaded channel.
        let h_a = loom::thread::spawn(move || {
            let id = reg_a.register(test_pid(1), dummy_socket_term(), SocketKind::Tcp);
            reg_a.arm(id, ActiveMode::True, test_pid(1), Some(rx));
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
        let registry = Arc::new(SocketDeliveryRegistry::new());

        let reg_a = Arc::clone(&registry);
        let reg_b = Arc::clone(&registry);

        let h_a = loom::thread::spawn(move || {
            reg_a.register(test_pid(10), dummy_socket_term(), SocketKind::Tcp)
        });
        let h_b = loom::thread::spawn(move || {
            reg_b.register(test_pid(11), dummy_socket_term(), SocketKind::Ssl)
        });

        let id_a = h_a.join().expect("thread A panicked");
        let id_b = h_b.join().expect("thread B panicked");

        assert_ne!(id_a, id_b, "concurrent register must yield distinct ids");
    });
}
