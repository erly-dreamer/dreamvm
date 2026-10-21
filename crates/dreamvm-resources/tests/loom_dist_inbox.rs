//! Loom concurrency tests for the distributed inbox and its sharded routing.
//!
//! Activated by `cfg(loom)`; not compiled or run during normal `cargo test`.
//! To run:
//!
//! ```text
//! RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources --test loom_dist_inbox
//! ```

#![cfg(loom)]

use dreamvm_resources::dist_inbox::{DistEvent, DistInbox, DistInboxReceiver, DistInboxSender};
use dreamvm_resources::scheduler_doorbell::SchedulerDoorbell;
use dreamvm_term::{OwnedTerm, Pid, VmIdentityDomain};
use erly_symbols::Atom;
use loom::sync::Arc;

type DistSignal = DistEvent;

fn test_pid(n: u32) -> Pid {
    let node = Atom::from_utf8(b"nonode@nohost").expect("atom");
    Pid::external(erly_symbols::Pid::new(node, n, 0, 0))
}

fn send_event(n: u32) -> DistSignal {
    DistEvent::Send {
        to: test_pid(n),
        message: dreamvm_resources::cross_sched::OwnedMessageEnvelope::new(
            OwnedTerm::portable_small(n as i64).expect("small"),
            dreamvm_resources::cross_sched::StagedToken::Preserve,
            false,
            dreamvm_resources::cross_sched::SelectedMessageFrom::Process(test_pid(0)),
        ),
    }
}

fn signal_id(sig: &DistSignal) -> u32 {
    match sig {
        DistEvent::Send { to, .. } => to.to_erly().id(),
        _ => panic!("unexpected signal variant"),
    }
}

struct DistInboxRouter {
    senders: Vec<DistInboxSender>,
    receivers: Vec<DistInboxReceiver>,
    doorbells: Vec<std::sync::Arc<SchedulerDoorbell>>,
}

impl DistInboxRouter {
    fn with_shards(shards: usize) -> Self {
        let domain = VmIdentityDomain::new();
        let mut senders = Vec::with_capacity(shards);
        let mut receivers = Vec::with_capacity(shards);
        let mut doorbells = Vec::with_capacity(shards);
        for _ in 0..shards {
            let doorbell = std::sync::Arc::new(SchedulerDoorbell::new());
            let (tx, rx) = DistInbox::new_waking(domain.clone(), std::sync::Arc::clone(&doorbell));
            senders.push(tx);
            receivers.push(rx);
            doorbells.push(doorbell);
        }
        Self {
            senders,
            receivers,
            doorbells,
        }
    }

    fn shard(&self, index: usize) -> &DistInboxSender {
        &self.senders[index]
    }

    fn receiver(&self, index: usize) -> &DistInboxReceiver {
        &self.receivers[index]
    }

    fn doorbell(&self, index: usize) -> &std::sync::Arc<SchedulerDoorbell> {
        &self.doorbells[index]
    }
}

#[test]
fn concurrent_pushes_and_owner_drain_preserve_all_signals_and_doorbell() {
    loom::model(|| {
        let router = Arc::new(DistInboxRouter::with_shards(2));
        let router_a = Arc::clone(&router);
        let router_b = Arc::clone(&router);

        let h_a = loom::thread::spawn(move || {
            router_a.shard(0).push(send_event(1));
        });
        let h_b = loom::thread::spawn(move || {
            router_b.shard(0).push(send_event(2));
        });

        let mut drained = Vec::new();
        let _ = router.doorbell(0).take();
        router.receiver(0).drain_into(&mut drained);

        h_a.join().unwrap();
        h_b.join().unwrap();

        let _ = router.doorbell(0).take();
        router.receiver(0).drain_into(&mut drained);

        assert!(
            !(router.doorbell(0).is_pending() == false && !router.receiver(0).is_empty()),
            "no signal remains queued with doorbell false"
        );
        assert_eq!(drained.len(), 2);
    });
}

#[test]
fn take_front_restore_front_races_concurrent_push_preserving_head() {
    loom::model(|| {
        let (tx, rx) = DistInbox::new_in_domain(VmIdentityDomain::new());
        tx.push(send_event(1));
        let head = rx.take_front().expect("take head");
        assert_eq!(signal_id(&head), 1);

        let tx_clone = tx.clone();
        let h = loom::thread::spawn(move || {
            tx_clone.push(send_event(2));
        });

        rx.restore_front(head);
        h.join().unwrap();

        assert_eq!(rx.depth(), 2);
        assert!(!rx.is_empty());

        let mut drained = rx.drain();
        assert_eq!(drained.len(), 2);
        assert_eq!(signal_id(&drained[0]), 1);
        assert_eq!(signal_id(&drained[1]), 2);
        assert!(rx.is_empty());
    });
}

#[test]
fn primary_shard_forwarding_to_home_shard_preserves_delivery() {
    loom::model(|| {
        let router = Arc::new(DistInboxRouter::with_shards(2));
        let router_prod = Arc::clone(&router);

        let h = loom::thread::spawn(move || {
            router_prod.shard(0).push(send_event(42));
        });

        // Owner drains shard 0 and forwards to shard 1
        let mut forwarded = Vec::new();
        router.receiver(0).drain_into(&mut forwarded);
        for sig in forwarded {
            router.shard(1).push(sig);
        }

        h.join().unwrap();

        let mut sweep = Vec::new();
        router.receiver(0).drain_into(&mut sweep);
        for sig in sweep {
            router.shard(1).push(sig);
        }

        let mut final_drain = Vec::new();
        router.receiver(1).drain_into(&mut final_drain);

        assert_eq!(final_drain.len(), 1);
        assert_eq!(signal_id(&final_drain[0]), 42);
    });
}
