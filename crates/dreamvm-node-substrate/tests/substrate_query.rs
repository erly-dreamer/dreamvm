//! Integration tests for authoritative `SubstrateQuery` reads.
//!
//! These cases distinguish the scheduler's state from a transmitter-local
//! snapshot:
//!
//! - `is_process_alive(pid)` for a pid the Tx never spawned, that is alive in
//!   the scheduler's real resident set (snapshot would have no record) -> `true`; after
//!   the scheduler reaps the pid -> `false` (the snapshot can never observe a
//!   death it did not cause).
//! - `whereis(name)` for a name registered directly with the scheduler by another
//!   producer (not via the Tx's `register`) -> resolves the pid (snapshot only
//!   knows only the host's own names, so it would return `None`).
//!
//! # Why two threads
//!
//! The query is a synchronous round-trip: the Tx (drive-task side) blocks on a
//! one-shot the scheduler fills in `drain_substrate_queries` (run inside
//! `run_one`). The blocking side and the answering side must be different
//! threads or the block deadlocks (the same constraint the production host has:
//! the drive task is a tokio thread, the scheduler its own thread). So this test
//! runs the `Scheduler` on a worker thread looping `run_one()`, and issues the
//! queries from the main thread.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, FunctionIr, Instruction, Label, LabelOffsets, PortableModuleAtomImage, Register,
};
use dreamvm_node_substrate::{BreakInfoKind, DreamSubstrateTx, SubstrateQuery, query_kill_process};
use dreamvm_process::{ExitReason, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{AtomIndex, Pid as DreamPid};
use erly_node_substrate::NodeSubstrate;
use erly_symbols::Atom;

const NODE: &str = "dream_query@localhost";

fn break_info_value(rendered: &str, label: &str) -> u64 {
    rendered
        .lines()
        .find_map(|line| line.strip_prefix(label))
        .unwrap_or_else(|| panic!("missing {label} in break info:\n{rendered}"))
        .parse()
        .unwrap_or_else(|_| panic!("{label} is not an integer in break info:\n{rendered}"))
}

fn spawn_parked_receiver(scheduler: &mut Scheduler) -> dreamvm_term::Pid {
    let module_atom = Atom::known("substrate_query_receiver");
    let function_atom = Atom::known("loop");
    let atom_image = PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
        .expect("portable atom image");
    let module_name = atom_image
        .locus_of(&module_atom)
        .expect("module atom belongs to its image");
    let function_locus = atom_image
        .locus_of(&function_atom)
        .expect("function atom belongs to its image");
    let function_name = scheduler
        .atom_table()
        .intern("loop")
        .expect("intern function name");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(2),
            dst: Register::X(0),
        },
        Instruction::Wait { start: Label(2) },
        Instruction::Label { n: 2 },
        Instruction::Wait { start: Label(1) },
    ];
    let mut label_offsets = LabelOffsets::new();
    for (offset, instruction) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instruction {
            label_offsets.insert(Label(*n), offset);
        }
    }
    let module = DreamModule::with_defaults(
        atom_image,
        module_name,
        vec![FunctionIr {
            name: function_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact query-receiver owner");
    let pid = scheduler.spawn_activated_module(
        module,
        EntryPoint {
            function: function_name,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    for _ in 0..16 {
        if matches!(scheduler.run_one(), RunResult::Drained) {
            break;
        }
    }
    pid
}

fn scheduler() -> Scheduler {
    Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock")
}

fn named_scheduler() -> Scheduler {
    let scheduler = scheduler();
    let domain = scheduler.vm_identity_domain();
    let incarnation = domain
        .begin_distribution_incarnation()
        .expect("fresh scheduler accepts a distribution incarnation");
    let mut reservation = dreamvm_term::NodeIdentityReservation::select(
        erly_symbols::NodeName::parse(NODE).expect("valid test node"),
        0,
    );
    domain
        .activate_distribution(&incarnation, &mut reservation)
        .expect("test node activation succeeds");
    drop(incarnation);
    scheduler
}

/// A control message from the test (main thread) to the scheduler worker thread.
enum Ctl {
    /// Reap the named pid (drive its `exit_process`), then ack.
    Kill(DreamPid, std::sync::mpsc::Sender<()>),
    /// Stop the worker loop.
    Stop,
}

#[test]
fn substrate_query_answers_authoritatively_when_snapshot_would_be_wrong() {
    // Channels carrying the scheduler-thread-built handles back to the test.
    let (setup_tx, setup_rx) = channel();
    let (ctl_tx, ctl_rx) = channel::<Ctl>();

    let worker = std::thread::spawn(move || {
        let mut sched = scheduler();

        // Admit a real resident the Tx does not know about, and register a name
        // directly with the scheduler (not via the Tx). The push-only
        // snapshot would miss both.
        let live_pid = sched.test_admit_resident(SpawnOpts::default());
        let name = Atom::from_utf8(b"directly_registered").expect("valid atom");
        let _ = sched.register_name(AtomIndex::pack(name.clone(), 0, 0), live_pid.clone());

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
                    sched.terminate_process(&pid, ExitReason::Normal);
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
    let tx = DreamSubstrateTx::with_query(
        host_op_tx,
        query_tx.clone(),
        pid_gen,
        Arc::clone(&atom_table),
    );

    // --- whereis: the name was registered directly with the scheduler, never via the
    // Tx, so the push-only snapshot would return None. The authoritative query
    // resolves the pid. ---
    assert_eq!(
        tx.whereis(&name),
        Some(live_pid.to_erly()),
        "authoritative whereis must resolve a name registered directly in the \
         scheduler (the push-only snapshot would miss it)"
    );

    // --- is_process_alive: the pid is alive in the resident set, and the Tx never
    // spawned it, so the snapshot has no record -- the authoritative query reads
    // the scheduler owner and returns true. ---
    assert!(
        tx.is_process_alive(&live_pid.to_erly()),
        "authoritative is_process_alive must read the live resident (true)"
    );

    let remote = DreamPid::external(erly_symbols::Pid::new(Atom::known("peer@host"), 42, 0, 1));
    let (remote_tx, remote_rx) = channel();
    query_tx
        .send(SubstrateQuery::IsProcessAlive {
            pid: remote,
            reply: remote_tx,
        })
        .expect("query lane remains open");
    assert!(
        remote_rx.recv().expect("the remote query replies"),
        "the BEAM host query keeps nonlocal liveness conservative"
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
        !tx.is_process_alive(&live_pid.to_erly()),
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

/// Typed off-VM `registered()`, `process_summary()`, and `memory()` reads
/// round-trip a `SubstrateQuery` to the scheduler drain and read the
/// authoritative scheduler state -- the same
/// scheduler-worker harness as above (a synchronous round-trip needs the
/// answering side on a different thread).
#[test]
fn introspection_twin_reads_the_authoritative_table_off_vm() {
    let (setup_tx, setup_rx) = channel();
    let (stop_tx, stop_rx) = channel::<()>();

    let worker = std::thread::spawn(move || {
        let mut sched = scheduler();
        // Two live processes, one carrying a directly-registered name.
        let named_pid = sched.test_admit_resident(SpawnOpts::default());
        let _other = sched.test_admit_resident(SpawnOpts::default());
        let name = Atom::from_utf8(b"summary_target").expect("valid atom");
        let _ = sched.register_name(AtomIndex::pack(name.clone(), 0, 0), named_pid.clone());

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
    // snapshot, holding only the host's own names, would miss it).
    assert!(
        tx.registered().contains(&name),
        "the authoritative registered() must see a name registered by another producer"
    );

    // process_summary(pid): a typed lens on the named process -- real fields,
    // the registered name resolved.
    let summary = tx
        .process_summary(&named_pid.to_erly())
        .expect("a live process has a summary");
    assert_eq!(summary.pid, named_pid.to_erly());
    assert_eq!(summary.registered_name.as_ref(), Some(&name));
    assert_eq!(summary.status, "runnable");
    assert_eq!(summary.message_queue_len, 0);
    assert_eq!(summary.pending_message_count, 0);
    assert_eq!(summary.pending_signal_count, 0);
    assert_eq!(summary.pending_message_limit, None);
    assert_eq!(summary.pending_signal_limit, None);
    assert_eq!(summary.heap_words, 0);
    assert_eq!(summary.reductions, 0);
    assert_eq!(summary.initial_call, None);
    assert!(!summary.trap_exit);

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

#[test]
fn pid_queries_follow_the_target_to_its_resident_scheduler() {
    let primary = scheduler();
    let set = SchedulerSet::build_with_home_of(primary, 2, Arc::new(|_| 1));
    let schedulers = set.into_schedulers();
    let query_tx = schedulers[0].substrate_query_sender();
    let identity_domain = schedulers[0].vm_identity_domain().clone();

    let stop = Arc::new(AtomicBool::new(false));
    let (target_tx, target_rx) = channel();
    let workers: Vec<_> = schedulers
        .into_iter()
        .enumerate()
        .map(|(index, mut scheduler)| {
            let stop = Arc::clone(&stop);
            let target_tx = target_tx.clone();
            std::thread::spawn(move || {
                if index == 1 {
                    target_tx
                        .send(spawn_parked_receiver(&mut scheduler))
                        .expect("send resident target");
                }
                while !stop.load(Ordering::Acquire) {
                    scheduler.run_one();
                    std::thread::yield_now();
                }
            })
        })
        .collect();
    drop(target_tx);

    let target = target_rx.recv().expect("resident worker sends target");
    let stale_target = identity_domain
        .mint_pid(target.id(), target.serial().wrapping_add(1))
        .expect("a stale serial remains a valid local pid identity");

    let (summary_tx, summary_rx) = channel();
    query_tx
        .send(SubstrateQuery::ProcessSummary {
            pid: target.clone(),
            reply: summary_tx.into(),
        })
        .expect("primary scheduler query lane remains open");
    assert!(
        summary_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("resident scheduler replies to the summary query")
            .is_some(),
        "a handle wired to scheduler 1 must read a process resident on scheduler 2"
    );
    let (stale_tx, stale_rx) = channel();
    query_tx
        .send(SubstrateQuery::ProcessSummary {
            pid: stale_target.clone(),
            reply: stale_tx.into(),
        })
        .expect("primary scheduler query lane remains open");
    assert!(
        stale_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("the resident scheduler replies to a stale summary")
            .is_none(),
        "a wire-shaped pid with the wrong serial has no summary"
    );
    let (alive_tx, alive_rx) = channel();
    query_tx
        .send(SubstrateQuery::IsProcessAlive {
            pid: target.clone(),
            reply: alive_tx,
        })
        .expect("primary scheduler query lane remains open");
    assert!(
        alive_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("resident scheduler replies"),
        "liveness must be read from the resident scheduler"
    );
    let (stale_alive_tx, stale_alive_rx) = channel();
    query_tx
        .send(SubstrateQuery::IsProcessAlive {
            pid: stale_target,
            reply: stale_alive_tx,
        })
        .expect("primary scheduler query lane remains open");
    assert!(
        !stale_alive_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("the resident scheduler replies to stale liveness"),
        "a wire-shaped pid with the wrong serial is not alive"
    );
    assert!(query_kill_process(&query_tx, target.clone()));

    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let (reply, reply_rx) = channel();
        query_tx
            .send(SubstrateQuery::IsProcessAlive {
                pid: target.clone(),
                reply,
            })
            .expect("primary scheduler query lane remains open");
        if !reply_rx
            .recv_timeout(Duration::from_millis(200))
            .expect("resident scheduler replies while the process exits")
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the routed kill signal must eventually reap the sibling process"
        );
        std::thread::sleep(Duration::from_millis(1));
    }

    let (absent_tx, absent_rx) = channel();
    query_tx
        .send(SubstrateQuery::ProcessSummary {
            pid: target,
            reply: absent_tx.into(),
        })
        .expect("primary scheduler query lane remains open");
    assert!(
        absent_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("the resident scheduler replies after retirement")
            .is_none(),
        "a retired exact pid has no summary"
    );

    stop.store(true, Ordering::Release);
    for worker in workers {
        worker.join().expect("scheduler worker joins");
    }
}

#[test]
fn shared_name_queries_are_node_wide_without_pid_routing() {
    let primary = scheduler();
    let set = SchedulerSet::build_with_home_of(primary, 2, Arc::new(|_| 1));
    let mut schedulers = set.into_schedulers();
    let sibling_pid = schedulers[1].test_admit_resident(SpawnOpts::default());
    let name = Atom::from_utf8(b"sibling_registered").expect("valid atom");
    schedulers[1]
        .register_name(AtomIndex::pack(name.clone(), 0, 0), sibling_pid.clone())
        .expect("register sibling-owned name");

    let (primary_reply, primary_rx) = channel();
    schedulers[0]
        .substrate_query_sender()
        .send(SubstrateQuery::Whereis {
            name: name.clone(),
            reply: primary_reply,
        })
        .expect("primary query lane remains open");
    schedulers[0].run_one();
    assert_eq!(
        primary_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("primary scheduler replies"),
        Some(sibling_pid.clone()),
        "the node-global name registry must expose a sibling registration"
    );

    let (sibling_reply, sibling_rx) = channel();
    schedulers[1]
        .substrate_query_sender()
        .send(SubstrateQuery::Whereis {
            name,
            reply: sibling_reply,
        })
        .expect("sibling query lane remains open");
    schedulers[1].run_one();
    assert_eq!(
        sibling_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("sibling scheduler replies"),
        Some(sibling_pid),
        "every scheduler reads the same node-global name registry"
    );
}

#[test]
fn memory_query_aggregates_every_scheduler_table() {
    let primary = scheduler();
    let set = SchedulerSet::build_with_home_of(primary, 2, Arc::new(|pid| pid.id() as usize % 2));
    let mut schedulers = set.into_schedulers();

    schedulers[0].test_admit_resident(SpawnOpts::default());
    schedulers[1].test_admit_resident(SpawnOpts::default());

    let first = schedulers[0].test_with_resident_ops(|residents| residents.memory_stats());
    let second = schedulers[1].test_with_resident_ops(|residents| residents.memory_stats());
    let (reply, reply_rx) = channel();
    schedulers[0]
        .substrate_query_sender()
        .send(SubstrateQuery::Memory {
            reply: reply.into(),
        })
        .expect("primary query lane remains open");

    // The first pass turns the public query into one local contribution per
    // scheduler. The following passes compute those parts under each table's
    // owner; the last part completes the original reply.
    schedulers[0].run_one();
    schedulers[0].run_one();
    schedulers[1].run_one();

    let total = reply_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("the last scheduler contribution completes the query");
    assert_eq!(
        total.process_count,
        first.process_count + second.process_count
    );
    assert_eq!(
        total.total_heap_words,
        first.total_heap_words + second.total_heap_words
    );
    assert_eq!(
        total.total_message_queue_len,
        first.total_message_queue_len + second.total_message_queue_len
    );
}

#[test]
fn memory_query_does_not_return_a_partial_total_after_sibling_shutdown() {
    let primary = scheduler();
    let set = SchedulerSet::build_with_home_of(primary, 2, Arc::new(|_| 0));
    let mut schedulers = set.into_schedulers();
    let stopped = schedulers.pop().expect("second scheduler");
    drop(stopped);

    let (reply, reply_rx) = channel();
    schedulers[0]
        .substrate_query_sender()
        .send(SubstrateQuery::Memory {
            reply: reply.into(),
        })
        .expect("primary query lane remains open");
    schedulers[0].run_one();

    assert!(
        matches!(
            reply_rx.recv_timeout(Duration::from_secs(1)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        ),
        "a stopped sibling must fail the node-wide query, not return the primary table alone"
    );
}

#[test]
fn process_break_queries_aggregate_every_scheduler_table_in_otp_order() {
    let primary = scheduler();
    let set = SchedulerSet::build_with_home_of(primary, 2, Arc::new(|pid| pid.id() as usize % 2));
    let mut schedulers = set.into_schedulers();

    let first = schedulers[0].test_admit_resident(SpawnOpts::default());
    let second = schedulers[1].test_admit_resident(SpawnOpts::default());

    let (proc_reply, proc_rx) = channel();
    schedulers[0]
        .substrate_query_sender()
        .send(SubstrateQuery::BreakInfo {
            kind: BreakInfoKind::ProcInfo,
            reply: proc_reply,
        })
        .expect("primary query lane remains open");
    schedulers[0].run_one();
    schedulers[0].run_one();
    schedulers[1].run_one();

    let proc_info = proc_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("the last scheduler contribution completes proc info");
    let first_marker = format!("=proc:{first}");
    let second_marker = format!("=proc:{second}");
    let first_pos = proc_info
        .find(&first_marker)
        .expect("proc info includes the primary-owned process");
    let second_pos = proc_info
        .find(&second_marker)
        .expect("proc info includes the sibling-owned process");
    assert_eq!(
        first_pos < second_pos,
        first.id() < second.id(),
        "proc info follows OTP's low-to-high process-table walk"
    );

    let (killer_reply, killer_rx) = channel();
    schedulers[0]
        .substrate_query_sender()
        .send(SubstrateQuery::ProcessKillerList {
            reply: killer_reply,
        })
        .expect("primary query lane remains open");
    schedulers[0].run_one();
    schedulers[0].run_one();
    schedulers[1].run_one();

    let entries = killer_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("the last scheduler contribution completes the killer list");
    assert!(
        entries.iter().any(|entry| entry.pid == first),
        "killer list includes the primary-owned process"
    );
    assert!(
        entries.iter().any(|entry| entry.pid == second),
        "killer list includes the sibling-owned process"
    );
    assert!(
        entries
            .windows(2)
            .all(|pair| pair[0].pid.id() > pair[1].pid.id()),
        "killer list follows OTP's high-to-low process-table walk"
    );
    for entry in entries {
        assert_eq!(
            entry
                .info
                .lines()
                .filter(|line| line.starts_with("State:"))
                .count(),
            1,
            "each DREAM process block mirrors OTP's single State: line"
        );
    }
}

#[test]
fn process_break_queries_do_not_return_partial_lists_after_sibling_shutdown() {
    let primary = scheduler();
    let set = SchedulerSet::build_with_home_of(primary, 2, Arc::new(|_| 0));
    let mut schedulers = set.into_schedulers();
    let stopped = schedulers.pop().expect("second scheduler");
    drop(stopped);

    let (proc_reply, proc_rx) = channel();
    schedulers[0]
        .substrate_query_sender()
        .send(SubstrateQuery::BreakInfo {
            kind: BreakInfoKind::ProcInfo,
            reply: proc_reply,
        })
        .expect("primary query lane remains open");
    schedulers[0].run_one();
    assert!(
        matches!(
            proc_rx.recv_timeout(Duration::from_secs(1)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        ),
        "a stopped sibling must fail proc info instead of returning a partial render"
    );

    let (killer_reply, killer_rx) = channel();
    schedulers[0]
        .substrate_query_sender()
        .send(SubstrateQuery::ProcessKillerList {
            reply: killer_reply,
        })
        .expect("primary query lane remains open");
    schedulers[0].run_one();
    assert!(
        matches!(
            killer_rx.recv_timeout(Duration::from_secs(1)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        ),
        "a stopped sibling must fail the killer list instead of returning a partial list"
    );
}

#[test]
fn process_break_queries_tolerate_dropped_replies() {
    let primary = scheduler();
    let set = SchedulerSet::build_with_home_of(primary, 2, Arc::new(|_| 0));
    let mut schedulers = set.into_schedulers();

    let (proc_reply, proc_rx) = channel();
    drop(proc_rx);
    schedulers[0]
        .substrate_query_sender()
        .send(SubstrateQuery::BreakInfo {
            kind: BreakInfoKind::ProcInfo,
            reply: proc_reply,
        })
        .expect("primary query lane remains open");
    schedulers[0].run_one();
    schedulers[0].run_one();
    schedulers[1].run_one();

    let (killer_reply, killer_rx) = channel();
    drop(killer_rx);
    schedulers[0]
        .substrate_query_sender()
        .send(SubstrateQuery::ProcessKillerList {
            reply: killer_reply,
        })
        .expect("primary query lane remains open");
    schedulers[0].run_one();
    schedulers[0].run_one();
    schedulers[1].run_one();
}

#[test]
fn system_info_sums_process_totals_without_multiplying_shared_state() {
    let primary = scheduler();
    let set = SchedulerSet::build_with_home_of(primary, 2, Arc::new(|pid| pid.id() as usize % 2));
    let mut schedulers = set.into_schedulers();
    schedulers[0].test_admit_resident(SpawnOpts::default());
    schedulers[1].test_admit_resident(SpawnOpts::default());

    let first = schedulers[0].test_with_resident_ops(|residents| residents.memory_stats());
    let second = schedulers[1].test_with_resident_ops(|residents| residents.memory_stats());
    let shared_once = schedulers[0].render_break_info(BreakInfoKind::SystemInfo);

    let (reply, reply_rx) = channel();
    schedulers[0]
        .substrate_query_sender()
        .send(SubstrateQuery::BreakInfo {
            kind: BreakInfoKind::SystemInfo,
            reply,
        })
        .expect("primary query lane remains open");
    schedulers[0].run_one();
    schedulers[0].run_one();
    schedulers[1].run_one();

    let node_wide = reply_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("the last scheduler contribution completes system info");
    assert_eq!(
        break_info_value(&node_wide, "Processes: "),
        (first.process_count + second.process_count) as u64
    );
    assert_eq!(
        break_info_value(&node_wide, "Process heap (words): "),
        (first.total_heap_words + second.total_heap_words) as u64
    );
    for label in ["Atoms: ", "Modules: ", "ETS tables: ", "Code (words): "] {
        assert_eq!(
            break_info_value(&node_wide, label),
            break_info_value(&shared_once, label),
            "{label} comes from the shared environment and must appear exactly once"
        );
    }
}

#[test]
fn system_info_does_not_return_partial_totals_after_sibling_shutdown() {
    let primary = scheduler();
    let set = SchedulerSet::build_with_home_of(primary, 2, Arc::new(|_| 0));
    let mut schedulers = set.into_schedulers();
    let stopped = schedulers.pop().expect("second scheduler");
    drop(stopped);

    let (reply, reply_rx) = channel();
    schedulers[0]
        .substrate_query_sender()
        .send(SubstrateQuery::BreakInfo {
            kind: BreakInfoKind::SystemInfo,
            reply,
        })
        .expect("primary query lane remains open");
    schedulers[0].run_one();
    assert!(
        matches!(
            reply_rx.recv_timeout(Duration::from_secs(1)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        ),
        "a stopped sibling must fail system info instead of returning partial process totals"
    );
}

#[test]
fn ets_and_port_break_views_follow_their_node_wide_ownership() {
    let primary = named_scheduler();
    let set = SchedulerSet::build_with_home_of(primary, 2, Arc::new(|pid| pid.id() as usize % 2));
    let mut schedulers = set.into_schedulers();

    // ETS is one registry shared through the scheduler environment. Creating
    // the logger table from one scheduler must therefore render one record,
    // not one copy per scheduler acknowledgement.
    schedulers[0].init_otp_logger_ets();
    let (ets_reply, ets_rx) = channel();
    schedulers[0]
        .substrate_query_sender()
        .send(SubstrateQuery::BreakInfo {
            kind: BreakInfoKind::DbTables,
            reply: ets_reply,
        })
        .expect("primary query lane remains open");
    schedulers[0].run_one();
    schedulers[0].run_one();
    schedulers[1].run_one();
    let ets = ets_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("all scheduler acknowledgements complete the ETS view");
    assert_eq!(
        ets.lines().filter(|line| *line == "Table: logger").count(),
        1,
        "the shared ETS snapshot must not be multiplied by scheduler count:\n{ets}"
    );

    // Ports stay with their owning scheduler. Both tables allocate from the
    // same VM-wide sequence, and the aggregate restores OTP's ascending table
    // walk across those independently owned records.
    let first_owner = schedulers[0].test_admit_resident(SpawnOpts::default());
    let second_owner = schedulers[1].test_admit_resident(SpawnOpts::default());
    let first_port = schedulers[0]
        .port_table_mut()
        .register_ram_file(false, first_owner)
        .expect("the primary table accepts its VM-owned process");
    let second_port = schedulers[1]
        .port_table_mut()
        .register_ram_file(false, second_owner)
        .expect("the sibling table accepts its VM-owned process");
    assert_ne!(
        first_port, second_port,
        "sibling port tables must share one VM-wide ID sequence"
    );
    assert_eq!(
        first_port.node_atom().as_str(),
        NODE,
        "port identities must carry the VM's configured node name"
    );
    assert_eq!(second_port.node_atom(), first_port.node_atom());

    let (port_reply, port_rx) = channel();
    schedulers[0]
        .substrate_query_sender()
        .send(SubstrateQuery::BreakInfo {
            kind: BreakInfoKind::PortInfo,
            reply: port_reply,
        })
        .expect("primary query lane remains open");
    schedulers[0].run_one();
    schedulers[0].run_one();
    schedulers[1].run_one();
    let ports = port_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("the last owned-port contribution completes the port view");
    let first_marker = format!("=port:{first_port}");
    let second_marker = format!("=port:{second_port}");
    let first_pos = ports
        .find(&first_marker)
        .expect("port view includes the primary-owned port");
    let second_pos = ports
        .find(&second_marker)
        .expect("port view includes the sibling-owned port");
    assert_eq!(
        first_pos < second_pos,
        first_port.id() < second_port.id(),
        "port info follows OTP's low-to-high port-table walk"
    );
}

#[test]
fn ets_and_port_break_views_fail_after_sibling_shutdown() {
    let primary = named_scheduler();
    let set = SchedulerSet::build_with_home_of(primary, 2, Arc::new(|_| 0));
    let mut schedulers = set.into_schedulers();
    let stopped = schedulers.pop().expect("second scheduler");
    drop(stopped);

    for kind in [BreakInfoKind::DbTables, BreakInfoKind::PortInfo] {
        let (reply, reply_rx) = channel();
        schedulers[0]
            .substrate_query_sender()
            .send(SubstrateQuery::BreakInfo { kind, reply })
            .expect("primary query lane remains open");
        schedulers[0].run_one();
        assert!(
            matches!(
                reply_rx.recv_timeout(Duration::from_secs(1)),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
            ),
            "{kind:?} must fail instead of returning a partial node view"
        );
    }
}
