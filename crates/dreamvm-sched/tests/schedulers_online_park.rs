//! `schedulers_online` park-gate: the substrate half of `system_flag(
//! schedulers_online, M)` (#170).
//!
//! #144/#180 landed the OBSERVABLE half: `system_flag(schedulers_online, M)`
//! validates `1..=schedulers`, stores the online count, and `system_info`
//! reflects it. That half is pure bookkeeping -- a reduced online count did NOT
//! stop the surplus scheduler threads executing. This test pins the SUBSTRATE
//! half: when the online count is reduced below a scheduler's id, that scheduler
//! goes OFFLINE -- it stops pulling work (`run_one_gated` reports `Drained` so
//! the caller parks) and EVACUATES its runnable processes onto the online
//! schedulers so none are stranded. Raising the count re-activates it.
//!
//! OTP parity (`erl_process.c::erts_set_schedulers_online`): the surplus
//! schedulers go inactive (suspended off the run queue, no process scheduling on
//! them) and their run queue is evacuated onto an online run queue; the M online
//! schedulers carry all the work; raising the online count resumes the suspended
//! schedulers.
//!
//! # Determinism
//!
//! The assertions are over structural counters -- which table owns which pid,
//! per-process reduction deltas, `has_runnable` -- driven single-threaded, so the
//! conclusions are deterministic (no wall-clock timing). `run_one_gated` is the
//! exact method the daemon's sibling drive loops call, so this exercises the real
//! work-pull gate, not a mock.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, mpsc};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, LabelOffsets, Register};
use dreamvm_node_substrate::{HostOp, SendDest, SubstrateQuery};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet, SpawnOpts};
use dreamvm_term::{OffHeapTerm, Pid as DreamPid, Term};
use erly_symbols::Atom;

type LocalPidKey = (u32, u32);

fn local_pid_key(scheduler: &Scheduler, pid: &DreamPid) -> LocalPidKey {
    pid.local_parts(scheduler.process_table().identity_domain())
        .expect("a scheduler test pid belongs to this VM")
}

fn assert_summary_after_admission(
    actual: &dreamvm_bif_traits::ProcessSummary,
    expected: &dreamvm_bif_traits::ProcessSummary,
    admitted_messages: usize,
) {
    assert_eq!(actual.pid, expected.pid);
    assert_eq!(actual.registered_name, expected.registered_name);
    assert_eq!(actual.status, expected.status);
    assert_eq!(actual.message_queue_len, expected.message_queue_len);
    assert_eq!(
        actual.pending_message_count,
        expected.pending_message_count + admitted_messages
    );
    assert_eq!(actual.pending_signal_count, expected.pending_signal_count);
    assert_eq!(actual.pending_message_limit, expected.pending_message_limit);
    assert_eq!(actual.pending_signal_limit, expected.pending_signal_limit);
    assert_eq!(actual.heap_words, expected.heap_words);
    assert_eq!(actual.reductions, expected.reductions);
    assert_eq!(actual.initial_call, expected.initial_call);
    assert_eq!(actual.trap_exit, expected.trap_exit);
}

/// A tight infinite CPU loop: `Label(1); CallOnly Label(1)`, the self tail call
/// `loop() -> loop().` compiles to. Stays runnable across slots (yields on
/// reduction-budget exhaustion, re-enqueues), so it is always
/// migratable/runnable and its `reductions` advance every slot it runs.
///
/// The self *call* is what makes the `reductions` claim true: reductions are
/// charged per call, so a bare `Jump` back to the label charges nothing and
/// leaves the counter frozen at 0 while the slot ends on the interpreter's
/// `SLOT_STEP_CAP` safety valve instead.
fn busy_loop_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, dreamvm_term::AtomIndex) {
    let mod_name = atoms
        .intern(&format!("busy_{suffix}"))
        .expect("intern module name");
    let func_name = atoms.intern("loop").expect("intern function name");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::CallOnly {
            arity: 0,
            label: Label(1),
        },
    ];
    let mut label_offsets = LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        mod_name,
        vec![FunctionIr {
            name: func_name.clone(),
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, func_name)
}

/// Spawn `count` CPU-bound loops on `sched`, returning their pids. They enter the
/// run queue Runnable but are not driven here.
fn spawn_busy_loops(sched: &mut Scheduler, count: usize) -> Vec<DreamPid> {
    let mut pids = Vec::with_capacity(count);
    for i in 0..count {
        let (module, func) = busy_loop_module(sched.atom_table(), &format!("p{i}"));
        let pid = sched.spawn(
            module,
            EntryPoint {
                function: func,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        pids.push(pid);
    }
    pids
}

/// A one-message receiver: park while empty, consume one delivery, then return.
fn receive_once_module(atoms: &AtomTable, suffix: &str) -> (DreamModule, dreamvm_term::AtomIndex) {
    let mod_name = atoms
        .intern(&format!("receive_once_{suffix}"))
        .expect("intern module name");
    let func_name = atoms.intern("run").expect("intern function name");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(2),
            dst: Register::X(0),
        },
        Instruction::RemoveMessage,
        Instruction::Return,
        Instruction::Label { n: 2 },
        Instruction::Wait { start: Label(1) },
    ];
    let mut label_offsets = LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 4);
    let module = DreamModule::with_defaults(
        mod_name,
        vec![FunctionIr {
            name: func_name.clone(),
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, func_name)
}

fn spawn_receive_once(sched: &mut Scheduler, suffix: &str) -> DreamPid {
    let (module, function) = receive_once_module(sched.atom_table(), suffix);
    let pid = sched.spawn(
        module,
        EntryPoint {
            function,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    for _ in 0..16 {
        if matches!(sched.run_one(), RunResult::Drained) {
            return pid;
        }
    }
    panic!("receive-once process did not park within the test budget");
}

/// Build an N-scheduler set with an explicit placement directory (the shared
/// PidGenerator mints pids across all N tables, so the pure `id % N` resolver
/// would not reflect where we seed). Mirrors the `steal_on_idle` harness.
fn build_set(
    n: usize,
) -> (
    Vec<Scheduler>,
    Arc<std::sync::Mutex<HashMap<LocalPidKey, usize>>>,
) {
    let placement: Arc<std::sync::Mutex<HashMap<LocalPidKey, usize>>> =
        Arc::new(std::sync::Mutex::new(HashMap::new()));
    let placement_for_resolver = Arc::clone(&placement);
    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let identity_domain = primary.process_table().identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
        primary,
        n,
        Arc::new(move |pid: &dreamvm_term::Pid| {
            pid.local_parts(&identity_domain)
                .and_then(|key| {
                    placement_for_resolver
                        .lock()
                        .expect("placement poisoned")
                        .get(&key)
                        .copied()
                })
                .unwrap_or(0)
        }),
    );
    (set.into_schedulers(), placement)
}

/// Set the mutable online count (what `system_flag(schedulers_online, M)`
/// writes). All siblings share one `Arc<Environment>`, so a store on any one is
/// visible to every scheduler's `is_online` / `run_one_gated`.
fn set_online(sched: &Scheduler, m: usize) {
    sched
        .vm_registries()
        .online_schedulers
        .store(m, Ordering::Relaxed);
}

/// Locate every pid in `wanted` across all scheduler tables, returning
/// `pid -> owner-index` and asserting no pid is duplicated across tables.
fn owners_of(scheds: &[Scheduler], wanted: &HashSet<LocalPidKey>) -> HashMap<LocalPidKey, usize> {
    let mut owner = HashMap::new();
    for (k, sched) in scheds.iter().enumerate() {
        for pid in sched.process_table().iter_pids() {
            let key = local_pid_key(sched, &pid);
            if wanted.contains(&key) {
                assert!(
                    owner.insert(key, k).is_none(),
                    "pid {pid:?} appears in more than one table (migration duplicated it)"
                );
            }
        }
    }
    owner
}

/// Core: reducing `schedulers_online` below a scheduler's id takes it OFFLINE --
/// it pulls no work (reports `Drained`) and EVACUATES its runnable processes onto
/// the online schedulers, which keep running them (no strand, no loss, no dup).
#[test]
fn offline_scheduler_evacuates_work_and_parks() {
    const N: usize = 4;
    const M: usize = 8; // busy loops seeded on the to-be-offline scheduler

    let (mut scheds, placement) = build_set(N);
    // Seed all M CPU loops on scheduler index 3 (id 4) -- the one we take offline.
    let seeded = spawn_busy_loops(&mut scheds[3], M);
    {
        let mut map = placement.lock().expect("placement poisoned");
        for p in &seeded {
            map.insert(local_pid_key(&scheds[3], p), 3);
        }
    }
    let seeded_set: HashSet<LocalPidKey> = seeded
        .iter()
        .map(|pid| local_pid_key(&scheds[3], pid))
        .collect();

    // Sanity: at full online (4) scheduler 3 owns all M and is runnable.
    assert_eq!(scheds[3].online_scheduler_count(), N);
    assert!(scheds[3].is_online(), "id 4 <= online 4 -> online");
    assert!(scheds[3].has_runnable_work(), "seeded loops are runnable");

    // Reduce online to 3: scheduler id 4 is now OFFLINE.
    set_online(&scheds[3], 3);
    assert!(!scheds[3].is_online(), "id 4 > online 3 -> offline");

    // One gated step on the offline scheduler: it must NOT run a seeded loop --
    // it evacuates them to the online schedulers (homes 0..3) and, with no pinned
    // residue, reports Drained (the caller would park). The seeded loops must be
    // GONE from its table, and none may have accrued reductions here.
    let step = scheds[3].run_one_gated();
    assert!(
        matches!(step, RunResult::Drained),
        "an offline scheduler with only migratable work evacuates + reports Drained, got {step:?}"
    );
    assert!(
        !scheds[3].has_runnable_work(),
        "the offline scheduler pulled no work: its run queue is empty after evacuation"
    );
    let still_on_3: Vec<_> = scheds[3]
        .process_table()
        .iter_pids()
        .filter(|pid| seeded_set.contains(&local_pid_key(&scheds[3], pid)))
        .collect();
    assert!(
        still_on_3.is_empty(),
        "no seeded loop is stranded on the offline scheduler; found {still_on_3:?}"
    );

    // Drive the ONLINE schedulers (0,1,2): they drain the migration handoffs,
    // install the migrants, and RUN them (reductions advance). Bounded passes.
    for _ in 0..(M * 20) {
        for online in scheds[..3].iter_mut() {
            let _ = online.run_one();
        }
    }

    // No loss / no dup: every seeded loop lives in exactly one online table.
    let owner = owners_of(&scheds, &seeded_set);
    assert_eq!(
        owner.len(),
        M,
        "every seeded loop must live in exactly one table after evacuation"
    );
    for (pid_key, k) in &owner {
        assert!(
            *k < 3,
            "seeded loop {pid_key:?} must live on an ONLINE scheduler (0..3), found on {k}"
        );
    }
    // No strand: every migrant is making progress on its online scheduler.
    for pid in &seeded {
        let owner_k = owner[&local_pid_key(&scheds[0], pid)];
        let reds = scheds[owner_k]
            .process_table()
            .get(pid)
            .map(|p| p.reductions)
            .unwrap_or(0);
        assert!(
            reds > 0,
            "migrant {pid:?} on online scheduler {owner_k} must run (reductions advanced), got {reds}"
        );
    }
}

#[test]
fn offline_scheduler_evacuates_a_parked_receiver_and_forwards_racing_ingress() {
    const ONLINE: usize = 0;
    const OFFLINE: usize = 1;

    let (mut scheds, placement) = build_set(2);
    for scheduler in &mut scheds {
        scheduler.set_steal_enabled(false);
    }
    let sender = spawn_receive_once(&mut scheds[ONLINE], "sender");
    let receiver = spawn_receive_once(&mut scheds[OFFLINE], "receiver");
    let idle_receiver = spawn_receive_once(&mut scheds[OFFLINE], "idle_receiver");
    {
        let mut placement = placement.lock().expect("placement poisoned");
        placement.insert(local_pid_key(&scheds[ONLINE], &sender), ONLINE);
        placement.insert(local_pid_key(&scheds[OFFLINE], &receiver), OFFLINE);
        placement.insert(local_pid_key(&scheds[OFFLINE], &idle_receiver), OFFLINE);
    }
    let reductions_before = scheds[OFFLINE]
        .process_table()
        .get(&receiver)
        .expect("receiver is parked on its original owner")
        .reductions;
    let idle_reductions_before = scheds[OFFLINE]
        .process_table()
        .get(&idle_receiver)
        .expect("idle receiver is parked on its original owner")
        .reductions;
    let (baseline_tx, baseline_rx) = mpsc::channel();
    scheds[OFFLINE]
        .substrate_query_sender()
        .send(SubstrateQuery::ProcessSummary {
            pid: receiver.clone(),
            reply: baseline_tx.into(),
        })
        .expect("offline-owner query lane remains open");
    let _ = scheds[OFFLINE].run_one();
    let baseline_summary = baseline_rx
        .try_recv()
        .expect("the current owner answers before evacuation")
        .expect("the parked receiver is live before evacuation");

    set_online(&scheds[ONLINE], 1);
    assert!(!scheds[OFFLINE].is_online());

    let sender_pid = sender.clone();
    let receiver_pid = receiver.clone();
    scheds[ONLINE]
        .host_op_sender()
        .send(HostOp::Send {
            from: sender_pid,
            dest: SendDest::LocalPid(receiver_pid.clone()),
            msg: OffHeapTerm::detach(&Term::atom(Atom::known("wake_offline_receiver"))),
        })
        .expect("online host-op lane remains alive");
    let (summary_tx, summary_rx) = mpsc::channel();
    scheds[ONLINE]
        .substrate_query_sender()
        .send(SubstrateQuery::ProcessSummary {
            pid: receiver_pid.clone(),
            reply: summary_tx.into(),
        })
        .expect("online query lane remains alive");
    let (alive_tx, alive_rx) = mpsc::channel();
    scheds[ONLINE]
        .substrate_query_sender()
        .send(SubstrateQuery::IsProcessAlive {
            pid: receiver_pid,
            reply: alive_tx,
        })
        .expect("online query lane remains alive");
    let _ = scheds[ONLINE].run_one();
    assert!(
        matches!(summary_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "the query is waiting at the receiver's old owner"
    );
    assert!(
        matches!(alive_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "liveness waits with the resident at its offline prior owner"
    );

    let gated = scheds[OFFLINE].run_one_gated();
    assert!(matches!(gated, RunResult::Drained));
    assert!(
        scheds[OFFLINE].process_table().get(&receiver).is_none(),
        "an offline worker must stop owning a movable parked receiver"
    );

    let _ = scheds[ONLINE].run_one();
    let summary = summary_rx
        .try_recv()
        .expect("the query follows the receiver's migration")
        .expect("the receiver is live when the new owner answers");
    assert!(
        alive_rx
            .try_recv()
            .expect("liveness follows the receiver's migration"),
        "the resident remains live after offline evacuation"
    );
    assert_summary_after_admission(&summary, &baseline_summary, 1);
    assert_eq!(
        summary.reductions, reductions_before,
        "the offline worker must not execute an ordinary receiver reduction"
    );

    for _ in 0..8 {
        let _ = scheds[ONLINE].run_one();
        if scheds[ONLINE].process_table().get(&receiver).is_none() {
            break;
        }
    }
    assert!(
        scheds[ONLINE].process_table().get(&receiver).is_none(),
        "the migrated receiver must consume the raced delivery and return on an online worker"
    );
    let idle = scheds[ONLINE]
        .process_table()
        .get(&idle_receiver)
        .expect("an idle parked receiver also migrates to the online worker");
    assert_eq!(
        idle.reductions, idle_reductions_before,
        "migration alone must not spuriously dispatch an idle parked receiver"
    );
}

/// Raising `schedulers_online` back re-activates a parked scheduler: it resumes
/// pulling and running work.
#[test]
fn raising_online_count_reactivates_scheduler() {
    const N: usize = 4;
    let (mut scheds, placement) = build_set(N);

    // Take scheduler id 4 offline; with an empty queue a gated step is Drained.
    set_online(&scheds[3], 3);
    assert!(!scheds[3].is_online());
    assert!(matches!(scheds[3].run_one_gated(), RunResult::Drained));

    // Seed fresh work on the (still offline) scheduler and confirm a gated step
    // does NOT run it (evacuation only; nothing online-resident yet to strand).
    let fresh = spawn_busy_loops(&mut scheds[3], 2);
    {
        let mut map = placement.lock().expect("placement poisoned");
        for p in &fresh {
            map.insert(local_pid_key(&scheds[3], p), 3);
        }
    }
    let _ = scheds[3].run_one_gated(); // offline: evacuates, does not run locally
    for pid in &fresh {
        let reds = scheds[3]
            .process_table()
            .get(pid)
            .map(|p| p.reductions)
            .unwrap_or(0);
        assert_eq!(reds, 0, "offline scheduler must not run {pid:?} locally");
    }

    // Raise online back to 4: scheduler id 4 is online again. Seed and run.
    set_online(&scheds[3], N);
    assert!(scheds[3].is_online(), "id 4 <= online 4 -> online again");
    let resumed = spawn_busy_loops(&mut scheds[3], 3);
    for _ in 0..30 {
        let _ = scheds[3].run_one_gated();
    }
    for pid in &resumed {
        let reds = scheds[3]
            .process_table()
            .get(pid)
            .map(|p| p.reductions)
            .unwrap_or(0);
        assert!(
            reds > 0,
            "a re-activated scheduler must run its work; {pid:?} has reductions {reds}"
        );
    }
}

/// Default (all schedulers online) is unchanged: `run_one_gated == run_one` for
/// every scheduler, each runs its own work, and no migration override is written.
#[test]
fn all_online_default_runs_every_scheduler_with_no_migration() {
    const N: usize = 4;
    let (mut scheds, placement) = build_set(N);

    // Online count is N by construction (`system_info(schedulers_online) == N`).
    assert_eq!(scheds[0].online_scheduler_count(), N);

    // Seed one busy loop per scheduler; each is on its own home.
    let mut seeded_per: Vec<DreamPid> = Vec::with_capacity(N);
    for (k, sched) in scheds.iter_mut().enumerate() {
        let pid = spawn_busy_loops(sched, 1).pop().unwrap();
        placement
            .lock()
            .expect("placement poisoned")
            .insert(local_pid_key(sched, &pid), k);
        seeded_per.push(pid);
    }

    // Every scheduler is online: a gated step runs its local work.
    for _ in 0..20 {
        for sched in scheds.iter_mut() {
            assert!(sched.is_online());
            let _ = sched.run_one_gated();
        }
    }

    // Each seeded loop stayed on its OWN home scheduler and ran there: at full
    // online no scheduler is offline, so `run_one_gated` never evacuates -- it is
    // exactly `run_one`. (The spawn-time residency publish is unrelated to the
    // park-gate; what matters is no process was moved OFF its home by the gate.)
    for (k, pid) in seeded_per.iter().enumerate() {
        assert!(
            scheds[k].process_table().iter_pids().any(|p| &p == pid),
            "at full online, loop {pid:?} must stay on its home scheduler {k} (no evacuation)"
        );
        let reds = scheds[k]
            .process_table()
            .get(pid)
            .map(|p| p.reductions)
            .unwrap_or(0);
        assert!(
            reds > 0,
            "at full online scheduler {k} runs its own loop {pid:?}, reductions {reds}"
        );
    }
}
