//! Loom concurrency tests for port notification and profile journal reservations.
//!
//! Activated by `cfg(loom)`; not compiled or run during normal `cargo test`.
//! To run:
//!
//! ```text
//! RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources --test loom_port_notify
//! ```

#![cfg(loom)]

use dreamvm_resources::port_profile::{PortProfileJournal, PortProfileReservation};
use dreamvm_resources::scheduler_doorbell::SchedulerDoorbell;
use dreamvm_term::VmIdentityDomain;
use dreamvm_trace::message::TraceTimestampSnapshot;
use loom::sync::Arc;
use loom::sync::atomic::AtomicUsize;
use tokio::sync::Notify;

#[test]
fn scheduler_doorbell_ring_has_pending_and_take() {
    loom::model(|| {
        let doorbell = Arc::new(SchedulerDoorbell::new());
        let db = Arc::clone(&doorbell);

        let h = loom::thread::spawn(move || {
            db.ring();
        });

        let had_pending = doorbell.has_pending();
        let took = doorbell.take();
        h.join().unwrap();

        if !took && !had_pending {
            assert!(doorbell.has_pending());
            assert!(doorbell.take());
        }
        assert!(!doorbell.has_pending());
    });
}

#[test]
fn port_profile_journal_reserve_activate_front_pop_and_close_cancel() {
    loom::model(|| {
        let domain = VmIdentityDomain::new();
        let port = domain.mint_port(1).expect("port");
        let notify = std::sync::Arc::new(Notify::new());
        let journal = PortProfileJournal::new(notify);

        let cancelled_count = Arc::new(AtomicUsize::new(0));
        let cancel_c = Arc::clone(&cancelled_count);
        journal.bind_cancel(std::sync::Arc::new(move |_seq| {
            cancel_c.fetch_add(1, loom::sync::atomic::Ordering::Relaxed);
        }));

        let seq_counter = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(1));
        let seq_c = std::sync::Arc::clone(&seq_counter);
        journal.bind_timestamp(std::sync::Arc::new(move || {
            let s = seq_c.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Some((
                s,
                TraceTimestampSnapshot::Now {
                    mega_seconds: 0,
                    seconds: 0,
                    microseconds: 0,
                },
            ))
        }));

        let active = Arc::new(AtomicUsize::new(0));
        let token_1: Arc<PortProfileReservation> = journal
            .reserve(port.clone(), Arc::clone(&active))
            .expect("res1");
        let token_2: Arc<PortProfileReservation> = journal
            .reserve(port.clone(), Arc::clone(&active))
            .expect("res2");

        let h1 = loom::thread::spawn(move || {
            token_1.activate();
        });
        let h2 = loom::thread::spawn(move || {
            token_2.activate();
        });

        // Drain or cancel concurrently
        let mut edges = Vec::new();
        if let Some(edge) = journal.front() {
            edges.push(edge.sequence);
            journal.pop();
        }

        h1.join().unwrap();
        h2.join().unwrap();

        while let Some(edge) = journal.front() {
            edges.push(edge.sequence);
            journal.pop();
        }

        for window in edges.windows(2) {
            assert!(window[0] <= window[1], "edges must be monotonic FIFO");
        }

        journal.close_and_cancel();
        assert!(journal.front().is_none());
    });
}
