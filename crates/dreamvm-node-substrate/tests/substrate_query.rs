//! Integration test for the `SubstrateQuery` authoritative-read hatch
//! (ADR 0015 C10).
//!
//! Proves the hatch returns an answer the push-only snapshot would get WRONG:
//!
//! - `is_process_alive(pid)` for a pid the Tx never spawned, that is alive in
//!   the real `ProcessTable` (snapshot would have no record) -> `true`; after
//!   the scheduler reaps the pid -> `false` (the snapshot can never observe a
//!   death it did not cause).
//! - `whereis(name)` for a name registered DIRECTLY in the table by another
//!   producer (not via the Tx's `register`) -> resolves the pid (snapshot only
//!   knows the host's OWN names, so it would return `None`).
//!
//! # Why two threads
//!
//! The hatch is a synchronous round-trip: the Tx (drive-task side) blocks on a
//! one-shot the scheduler fills in `drain_substrate_queries` (run inside
//! `run_one`). The blocking side and the answering side MUST be different
//! threads or the block deadlocks (the same constraint the production host has:
//! the drive task is a tokio thread, the scheduler its own thread). So this test
//! runs the `Scheduler` on a worker thread looping `run_one()`, and issues the
//! queries from the main thread.

use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_node_substrate::DreamSubstrateTx;
use dreamvm_process::{ExitReason, SpawnOpts};
use dreamvm_sched::Scheduler;
use dreamvm_term::AtomIndex;
use erly_node_substrate::NodeSubstrate;
use erly_symbols::Atom;

const NODE: &str = "dream_query@localhost";

/// A control message from the test (main thread) to the scheduler worker thread.
enum Ctl {
    /// Reap the named pid (drive its `exit_process`), then ack.
    Kill(erly_symbols::Pid, std::sync::mpsc::Sender<()>),
    /// Stop the worker loop.
    Stop,
}

#[test]
fn substrate_query_answers_authoritatively_when_snapshot_would_be_wrong() {
    // Channels carrying the scheduler-thread-built handles back to the test.
    let (setup_tx, setup_rx) = channel();
    let (ctl_tx, ctl_rx) = channel::<Ctl>();

    let worker = std::thread::spawn(move || {
        let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));

        // Spawn a real process in the table the Tx knows NOTHING about, and
        // register a name DIRECTLY in the table (not via the Tx). The push-only
        // snapshot would miss both.
        let live_pid = sched.process_table_mut().spawn(SpawnOpts::default());
        let name = Atom::from_utf8(b"directly_registered").expect("valid atom");
        let _ = sched
            .process_table_mut()
            .register_name(AtomIndex::pack(name.clone(), 0, 0), live_pid.clone());

        // Hand the test everything it needs to build a query-wired Tx + the
        // pid/name to query.
        setup_tx
            .send((
                sched.host_op_sender(),
                sched.substrate_query_sender(),
                sched.arc_pid_gen(),
                sched.arc_atom_table(),
                live_pid.clone(),
                name,
            ))
            .expect("send setup");

        // Drive the scheduler: each run_one drains the query channel and answers
        // pending queries. Poll control between slots so the test can request a
        // kill mid-run.
        loop {
            sched.run_one();
            match ctl_rx.try_recv() {
                Ok(Ctl::Kill(pid, ack)) => {
                    sched
                        .process_table_mut()
                        .exit_process(&pid, ExitReason::Normal);
                    // One more slot so any queued effect settles, then ack.
                    sched.run_one();
                    let _ = ack.send(());
                }
                Ok(Ctl::Stop) => break,
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    // Avoid a hot spin; the queries are answered on the next slot.
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
            }
        }
    });

    let (host_op_tx, query_tx, pid_gen, atom_table, live_pid, name) =
        setup_rx.recv().expect("scheduler setup");

    // The query-wired Tx (what the global host's drive task builds).
    let tx = DreamSubstrateTx::with_query(host_op_tx, query_tx, pid_gen, Arc::clone(&atom_table));

    // --- whereis: the name was registered directly in the table, never via the
    // Tx, so the push-only snapshot would return None. The authoritative query
    // resolves the pid. ---
    assert_eq!(
        tx.whereis(&name),
        Some(live_pid.clone()),
        "authoritative whereis must resolve a name registered directly in the \
         table (the push-only snapshot would miss it)"
    );

    // --- is_process_alive: the pid is alive in the table, and the Tx never
    // spawned it, so the snapshot has no record -- the authoritative query reads
    // the table and returns true. ---
    assert!(
        tx.is_process_alive(&live_pid),
        "authoritative is_process_alive must read the live table (true)"
    );

    // Reap the pid on the scheduler thread, then re-query: the authoritative
    // answer flips to false. A push-only snapshot, which only ever answered
    // `true`, could never observe this death.
    let (ack_tx, ack_rx) = channel();
    ctl_tx
        .send(Ctl::Kill(live_pid.clone(), ack_tx))
        .expect("send kill");
    ack_rx.recv().expect("kill ack");

    assert!(
        !tx.is_process_alive(&live_pid),
        "after the scheduler reaps the pid, the authoritative query must read \
         false -- the death a push-only snapshot can never see"
    );

    // The name now resolves to a dead pid: whereis_name still has the binding
    // (exit unregisters it, so this should now be None -- the authoritative read
    // sees the unregister the snapshot would also miss).
    assert_eq!(
        tx.whereis(&name),
        None,
        "after the registered pid exits, the name is unregistered; the \
         authoritative whereis returns None"
    );

    ctl_tx.send(Ctl::Stop).expect("send stop");
    worker.join().expect("worker thread joins");
}

/// The E3 introspection twin's OFF-VM half: the typed `registered()` /
/// `process_summary()` / `memory()` reads round-trip a `SubstrateQuery` to the
/// scheduler drain and read the authoritative `ProcessTable` -- the same
/// scheduler-worker harness as above (a synchronous round-trip needs the
/// answering side on a different thread).
#[test]
fn introspection_twin_reads_the_authoritative_table_off_vm() {
    let (setup_tx, setup_rx) = channel();
    let (stop_tx, stop_rx) = channel::<()>();

    let worker = std::thread::spawn(move || {
        let mut sched = Scheduler::with_node(AtomTable::default(), BifTable::new(), Some(NODE));
        // Two live processes, one carrying a directly-registered name.
        let named_pid = sched.process_table_mut().spawn(SpawnOpts::default());
        let _other = sched.process_table_mut().spawn(SpawnOpts::default());
        let name = Atom::from_utf8(b"summary_target").expect("valid atom");
        let _ = sched
            .process_table_mut()
            .register_name(AtomIndex::pack(name.clone(), 0, 0), named_pid.clone());

        setup_tx
            .send((
                sched.host_op_sender(),
                sched.substrate_query_sender(),
                sched.arc_pid_gen(),
                sched.arc_atom_table(),
                named_pid.clone(),
                name,
            ))
            .expect("send setup");

        loop {
            sched.run_one();
            match stop_rx.try_recv() {
                Ok(()) | Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
    });

    let (host_op_tx, query_tx, pid_gen, atom_table, named_pid, name) =
        setup_rx.recv().expect("scheduler setup");
    let tx = DreamSubstrateTx::with_query(host_op_tx, query_tx, pid_gen, Arc::clone(&atom_table));

    // registered(): the directly-registered name is visible (a push-only
    // snapshot, holding only the host's OWN names, would miss it).
    assert!(
        tx.registered().contains(&name),
        "the authoritative registered() must see a name registered by another producer"
    );

    // process_summary(pid): a typed lens on the named process -- real fields,
    // the registered name resolved.
    let summary = tx
        .process_summary(&named_pid)
        .expect("a live process has a summary");
    assert_eq!(summary.pid, named_pid);
    assert_eq!(summary.registered_name.as_ref(), Some(&name));
    assert_eq!(
        summary.message_queue_len, 0,
        "a fresh process has an empty mailbox"
    );

    // memory(): node-wide aggregates -- at least our two spawned processes plus
    // the scheduler's own system processes.
    let mem = tx.memory();
    assert!(
        mem.process_count >= 2,
        "memory() counts the live processes (got {})",
        mem.process_count
    );

    stop_tx.send(()).expect("send stop");
    worker.join().expect("worker thread joins");
}
