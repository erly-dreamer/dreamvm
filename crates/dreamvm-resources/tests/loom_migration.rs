//! Loom concurrency harnesses for cross-table process migration.
//!
//! The scenarios cover handoff installation, send ordering, routing-override
//! consistency, and delivery that arrives before the process records.
//!
//! Activated by `cfg(loom)`; not compiled or run during a normal `cargo test`:
//!
//! ```text
//! RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources --test loom_migration
//! ```
//!
//! These join the inbox harnesses in `loom_cross_sched_inbox.rs`.
//! `dreamvm-resources` is the loom-buildable crate; `dreamvm-sched` cannot compile
//! under `--cfg loom` because its transitive `tokio::net` dependency is excluded.
//! The records a migration moves (`Process` / `Task`) are layer-6/7 types loom
//! cannot name; loom models the *transport* carrying an opaque payload (exactly
//! the shape used by `CrossSchedSignal`) plus the override directory's lock
//! discipline. See the verification section in
//! `docs/design/scheduler-migration.md` for the full coverage map.

#![cfg(loom)]

use dreamvm_resources::cross_sched::{
    Channel, CrossSchedSignal, MigratePayload, MigrationOverride, MigrationPayload,
};
use dreamvm_term::{OffHeapTerm, Pid, ReprView, Term};

/// A minimal `MigrationPayload` stand-in for the loom model. The real
/// `MigratableProcess` carries the opaque `Process` + `Task`; loom only needs to
/// see the payload move across the channel exactly once, so the stand-in carries
/// just the target pid (the routing key) -- the records are opaque cargo.
#[derive(Debug)]
struct LoomPayload {
    pid: Pid,
}

impl MigrationPayload for LoomPayload {
    fn target_pid(&self) -> &Pid {
        &self.pid
    }
    fn as_any(self: Box<Self>) -> Box<dyn std::any::Any> {
        self
    }
    fn clone_box(&self) -> Box<dyn MigrationPayload + Send> {
        Box::new(LoomPayload {
            pid: self.pid.clone(),
        })
    }
}

fn test_pid(serial: u32) -> Pid {
    let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("valid atom");
    Pid::external(erly_symbols::Pid::new(node, serial, 0, 0))
}

fn migrate_sig(pid: u32) -> CrossSchedSignal {
    CrossSchedSignal::Migrate(MigratePayload::new(Box::new(LoomPayload {
        pid: test_pid(pid),
    })))
}

fn send_sig(target: u32, n: i64) -> CrossSchedSignal {
    CrossSchedSignal::Send {
        target: test_pid(target),
        msg: OffHeapTerm::detach(&Term::int(n)),
        token: dreamvm_resources::cross_sched::StagedToken::Preserve,
        priority: false,
    }
}

fn send_payload(sig: &CrossSchedSignal) -> i64 {
    match sig {
        CrossSchedSignal::Send { msg, .. } => match msg.view() {
            ReprView::Int(i) => i,
            other => panic!("expected Int payload, got {other:?}"),
        },
        other => panic!("expected Send signal, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Harness #1: migration handoff no-loss (M1).
//
// The victim packs-and-routes a `Migrate` handoff onto the thief's inbox while a
// third scheduler concurrently routes an UNRELATED signal onto the same inbox;
// the thief drains. Assert: the migrated record is installed exactly once, never
// lost, never duplicated -- across every interleaving of the two producers vs.
// the consumer drain. (The record is opaque to loom; the assertion is the
// request -> grant -> install round-trip completes and the handoff appears
// exactly once in the drained stream.)
// ---------------------------------------------------------------------------

#[test]
fn migration_handoff_installed_exactly_once_under_concurrent_unrelated_signal() {
    loom::model(|| {
        let (tx, rx) = Channel::<CrossSchedSignal>::new();
        let tx_victim = tx.clone();
        let tx_other = tx.clone();

        // Victim routes the handoff for pid 42.
        let h_victim = loom::thread::spawn(move || tx_victim.send(migrate_sig(42)));
        // A third scheduler routes an unrelated Send to a different pid.
        let h_other = loom::thread::spawn(move || tx_other.send(send_sig(7, 1)));

        // The thief drains on its own thread (the run_one drain), racing both.
        let drainer = loom::thread::spawn(move || {
            let caught = rx.drain();
            (rx, caught)
        });

        h_victim.join().expect("victim panicked");
        h_other.join().expect("third scheduler panicked");
        let (rx, mut observed) = drainer.join().expect("drainer panicked");
        observed.extend(rx.drain());
        assert!(rx.is_empty(), "inbox empty after the final sweep");

        // Exactly one Migrate handoff, observed once (no loss, no dup).
        let migrate_count = observed
            .iter()
            .filter(|s| matches!(s, CrossSchedSignal::Migrate(_)))
            .count();
        assert_eq!(
            migrate_count, 1,
            "the migration handoff must be installed exactly once"
        );
        // The handoff carries the right pid (the record is intact).
        let migrated_pid = observed
            .iter()
            .find_map(|s| match s {
                CrossSchedSignal::Migrate(p) => Some(p.0.target_pid().clone()),
                _ => None,
            })
            .expect("the handoff must be present");
        assert_eq!(migrated_pid, test_pid(42));
    });
}

// ---------------------------------------------------------------------------
// Harness #6: migration FIFO flush (the ADR-0014 #6 harness, now buildable).
//
// Model "S sends to R, S migrates V->T, S sends to R again": the two sends go
// through R's SINGLE inbox channel (keyed by receiver, not sender), the second
// enqueued strictly after the first (the slot-boundary-pack invariant: S is
// packed only BETWEEN slots, after its first send already landed). Assert R
// observes S's two sends in send order across every interleaving of the migration
// handoff vs the sends.
//
// The migration handoff (S's records moving V->T) is modelled as a concurrent
// `Migrate` on the SAME inbox; the FIFO property under test is that R's two
// payload sends keep their relative order regardless of how the handoff
// interleaves.
// ---------------------------------------------------------------------------

#[test]
fn migration_fifo_flush_preserves_per_sender_send_order() {
    loom::model(|| {
        // R's inbox. S's two sends (serials 1 then 2) target R.
        let (r_tx, r_rx) = Channel::<CrossSchedSignal>::new();
        // T's inbox carries the migration handoff for S concurrently.
        let (t_tx, t_rx) = Channel::<CrossSchedSignal>::new();

        let r_tx_first = r_tx.clone();
        let r_tx_second = r_tx.clone();

        // S's first send lands on R BEFORE S migrates (program order on S's
        // thread: send 1, then the migrate handoff, then send 2). Modelling S's
        // single thread preserves that program order; loom explores how R's drain
        // and T's drain interleave against it.
        let s_thread = loom::thread::spawn(move || {
            r_tx_first.send(send_sig(100, 1)); // send 1 (on V)
            t_tx.send(migrate_sig(100)); // S migrates V->T
            r_tx_second.send(send_sig(100, 2)); // send 2 (on T)
        });

        // R drains its inbox concurrently.
        let r_drainer = loom::thread::spawn(move || {
            let caught: Vec<i64> = r_rx.drain().iter().map(send_payload).collect();
            (r_rx, caught)
        });

        s_thread.join().expect("sender S panicked");
        let (r_rx, mut r_observed) = r_drainer.join().expect("R drainer panicked");
        r_observed.extend(r_rx.drain().iter().map(send_payload));

        // The handoff reached T exactly once (the records are not lost in the
        // flush).
        let handoff = t_rx.drain();
        assert_eq!(handoff.len(), 1, "S's records reach T exactly once");

        // Per-sender FIFO: R observes S's sends in send order (1 before 2), no
        // matter how the migration interleaved.
        assert_eq!(
            r_observed,
            vec![1, 2],
            "R must observe S's two sends in send order across the migration \
             (the slot-boundary-pack + single-receiver-inbox FIFO invariant)"
        );
    });
}

// ---------------------------------------------------------------------------
// Harness #override: override directory consistency (M1).
//
// Model the victim publishing `P -> T` concurrently with a sibling reading
// `home_of(P)` to route a send. Assert the reader sees either the OLD home (None
// from the override -> the pure resolver applies -> forward-on-miss recovers) or
// the NEW home (Some(T) -> direct delivery) -- never a torn read that routes to a
// third scheduler. The sharded `RwLock` provides the happens-before edge; loom
// proves no interleaving drops or mis-routes.
// ---------------------------------------------------------------------------

#[test]
fn override_directory_read_sees_old_or_new_home_never_torn() {
    loom::model(|| {
        let domain = dreamvm_term::VmIdentityDomain::new();
        let ov = std::sync::Arc::new(MigrationOverride::new(domain.clone()));
        let pid = domain.mint_pid(55, 0).expect("test pid");
        const NEW_HOME: usize = 1;

        let ov_writer = std::sync::Arc::clone(&ov);
        let pid_w = pid.clone();
        // The victim publishes P -> NEW_HOME when it packs the process.
        let writer = loom::thread::spawn(move || {
            ov_writer.set(pid_w, NEW_HOME);
        });

        // A sibling reads home_of(P) to route a send, racing the publish.
        let ov_reader = std::sync::Arc::clone(&ov);
        let pid_r = pid.clone();
        let reader = loom::thread::spawn(move || ov_reader.get(&pid_r));

        writer.join().expect("override writer panicked");
        let read = reader.join().expect("override reader panicked");

        // The read is either None (pre-publish: pure resolver + forward-on-miss
        // recovers) or Some(NEW_HOME) (post-publish: direct delivery). Never a
        // torn value (a third, bogus home).
        assert!(
            read.is_none() || read == Some(NEW_HOME),
            "override read must see old (None) or new ({NEW_HOME}) home, never a \
             torn value; saw {read:?}"
        );

        // After the writer joins, the entry is definitively visible.
        assert_eq!(
            ov.get(&pid),
            Some(NEW_HOME),
            "post-publish, the override names the new home"
        );
    });
}

// ---------------------------------------------------------------------------
// Harness #strand: migration mailbox-strand (K-A chunk 5d).
//
// The bug: when P migrates to its new home T, the victim publishes the override
// (P -> T) BEFORE routing the Migrate handoff onto T's inbox. So a replier
// resolving home_of(P) = T routes its reply (a `Send` for P) onto T's inbox
// concurrently with the `Migrate` handoff. The two arrive in EITHER order on T's
// single inbox. When the `Send` is drained ahead of the `Migrate` (P not yet
// installed), a bare apply DROPS it.
//
// The fix (modelled here): T's drain BUFFERS a `Send` whose target is not yet
// resident (an inbound-migration arrival) and flushes the buffer the instant the
// `Migrate` installs the records. This harness models T's drain over the inbox
// channel + a residency set + the pending-arrivals buffer, and asserts the reply
// is delivered under EVERY interleaving of the two producers and the drain --
// never stranded.
//
// Loom models the transport (the cross-sched inbox `Channel`) and the drain's
// buffer/flush logic; the actual `Process`/`Task` records are opaque (mirroring
// harness #1). The invariant under test is purely the order-independence of the
// buffer+flush against the inbox merge race.
// ---------------------------------------------------------------------------

#[test]
fn migration_strand_reply_delivered_regardless_of_inbox_merge_order() {
    use std::collections::{HashMap, HashSet};

    loom::model(|| {
        // T's single cross-sched inbox. Both the reply Send and the Migrate
        // handoff for pid 77 are routed onto it from two different sender threads.
        let (t_tx, t_rx) = Channel::<CrossSchedSignal>::new();
        let tx_replier = t_tx.clone();
        let tx_victim = t_tx.clone();

        // The replier routes the reply Send for P (resolved home_of(P) = T).
        let replier = loom::thread::spawn(move || tx_replier.send(send_sig(77, 99)));
        // The victim routes the Migrate handoff for P onto T.
        let victim = loom::thread::spawn(move || tx_victim.send(migrate_sig(77)));

        // T drains its inbox and applies each signal through the chunk-5d
        // buffer/flush model: a Send for an absent pid is buffered; a Migrate
        // installs the pid AND flushes its buffered sends.
        let drainer = loom::thread::spawn(move || {
            // Drain in (possibly several) sweeps until both producers are done
            // and the inbox is empty -- mirrors the scheduler draining across
            // slots until quiescent.
            let mut resident: HashSet<u32> = HashSet::new();
            let mut buffer: HashMap<u32, Vec<i64>> = HashMap::new();
            let mut delivered: Vec<i64> = Vec::new();

            let sweep = |signals: Vec<CrossSchedSignal>,
                         resident: &mut HashSet<u32>,
                         buffer: &mut HashMap<u32, Vec<i64>>,
                         delivered: &mut Vec<i64>| {
                for sig in signals {
                    match sig {
                        CrossSchedSignal::Send { target, msg, .. } => {
                            let pid = target.id();
                            let n = match msg.view() {
                                ReprView::Int(i) => i,
                                other => panic!("expected Int, got {other:?}"),
                            };
                            if resident.contains(&pid) {
                                delivered.push(n); // already installed: deliver.
                            } else {
                                buffer.entry(pid).or_default().push(n); // strand: buffer.
                            }
                        }
                        CrossSchedSignal::Migrate(p) => {
                            let pid = p.0.target_pid().id();
                            resident.insert(pid); // records installed.
                            if let Some(pending) = buffer.remove(&pid) {
                                delivered.extend(pending); // flush buffered sends.
                            }
                        }
                        other => panic!("unexpected signal {other:?}"),
                    }
                }
            };

            // Two sweeps cover the worst case (one signal observed per sweep when
            // the producers and drain fully interleave); the final post-join sweep
            // below catches anything still queued.
            sweep(t_rx.drain(), &mut resident, &mut buffer, &mut delivered);
            sweep(t_rx.drain(), &mut resident, &mut buffer, &mut delivered);
            (t_rx, resident, buffer, delivered)
        });

        replier.join().expect("replier panicked");
        victim.join().expect("victim panicked");
        let (t_rx, mut resident, mut buffer, mut delivered) =
            drainer.join().expect("drainer panicked");

        // Final sweep after both producers joined: drain anything still queued and
        // apply it (the scheduler's later slots).
        for sig in t_rx.drain() {
            match sig {
                CrossSchedSignal::Send { target, msg, .. } => {
                    let pid = target.id();
                    let n = match msg.view() {
                        ReprView::Int(i) => i,
                        other => panic!("expected Int, got {other:?}"),
                    };
                    if resident.contains(&pid) {
                        delivered.push(n);
                    } else {
                        buffer.entry(pid).or_default().push(n);
                    }
                }
                CrossSchedSignal::Migrate(p) => {
                    let pid = p.0.target_pid().id();
                    resident.insert(pid);
                    if let Some(pending) = buffer.remove(&pid) {
                        delivered.extend(pending);
                    }
                }
                other => panic!("unexpected signal {other:?}"),
            }
        }

        assert!(t_rx.is_empty(), "inbox empty after the final sweep");
        // The migration installed P, and the reply was delivered exactly once --
        // never stranded in the buffer, never dropped, under any interleaving.
        assert!(resident.contains(&77), "the Migrate must install P");
        assert!(
            buffer.values().all(|v| v.is_empty()),
            "no reply left stranded in the pending-arrivals buffer"
        );
        assert_eq!(
            delivered,
            vec![99],
            "the reply reaches P exactly once regardless of inbox merge order"
        );
    });
}
