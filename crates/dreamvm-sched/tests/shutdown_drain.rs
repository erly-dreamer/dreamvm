//! Unit tests for `Scheduler::begin_shutdown_drain`,
//! `Scheduler::apply_kernel_shutdown_hooks`, and the `-shutdown_time`
//! teardown fence.
//!
//! # What these tests cover
//!
//! In a full OTP boot, `Scheduler::begin_shutdown_drain` asks the real
//! application controller to run its ordered terminate path. These unit tests
//! construct a deliberately minimal scheduler without that controller, so they
//! cover the fallback: enqueue `exit(Master, shutdown)` to every registered
//! application master and wake each parked master. After the call the scheduler
//! is ready for a bounded drain loop.
//!
//! `Scheduler::apply_kernel_shutdown_hooks` reads two `kernel` application
//! env keys before the drain:
//!
//! * `shutdown_func = {Mod, Fun}` -- spawns `Mod:Fun(shutdown)` and drives
//!   it to completion.  OTP: `application_controller:terminate/2` line 1264.
//!
//! * `shutdown_timeout = N` -- overrides the `-shutdown_time` CLI deadline
//!   with `N` when no CLI value was given.  OTP:
//!   `application_controller:terminate/2` line 1271.
//!
//! Scenarios tested:
//!
//! 1. **Well-behaved master** -- a process that enters `receive` and handles
//!    any message exits normally after receiving the shutdown signal (trap_exit
//!    is enabled so the `{'EXIT', From, shutdown}` arrives as a mailbox
//!    message). After `begin_shutdown_drain` plus the drain loop, the resident Store
//!    is empty.
//!
//! 2. **No-applications case** -- when no application masters are registered,
//!    `begin_shutdown_drain` is a no-op and Store run lanes stay empty.
//!
//! 3. **`shutdown_func` hook runs** -- when `kernel` env holds
//!    `shutdown_func = {my_shutdown_hook, run}`, `apply_kernel_shutdown_hooks`
//!    spawns the function and drives it to completion before the drain.
//!
//! 4. **`shutdown_timeout` overrides deadline** -- when `kernel` env holds
//!    `shutdown_timeout = 50` and no CLI `-shutdown_time` was given,
//!    `apply_kernel_shutdown_hooks` sets the effective deadline to 50 ms.
//!
//! # OTP citations
//!
//! - `application_controller.erl:1263`: iterates `S#state.running` and calls
//!   `exit(Id, shutdown)` for each master.
//! - `application_controller.erl:1264-1270`: reads `shutdown_func` env key
//!   and calls `catch M:F(Reason)`.
//! - `application_controller.erl:1271-1274`: reads `shutdown_timeout` env key.
//! - `init.erl:shutdown_pids/4`: drives the drain loop bounded by the
//!   `-shutdown_time` flag.
//! - Signal delivery: `erl_proc_sig_queue.c:handle_exit_signal` (trap_exit
//!   gate at line 4741).

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, Operand, Register};
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{AtomIndex, Term};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

/// Build a `DreamModule` that parks at `receive` (no match required).
///
/// The process accepts any single message and returns `ok`.  With `trap_exit`
/// enabled, a `shutdown` exit signal is converted to an `{'EXIT', From,
/// shutdown}` mailbox message which the `receive` accepts, causing a normal
/// exit.
fn receive_any_module(atom_table: &AtomTable) -> (DreamModule, AtomIndex) {
    let mod_name = atom_table.intern("shutdown_test_recv").expect("intern");
    let func_name = atom_table.intern("run").expect("intern");
    let ok_idx = atom_table.intern("ok").expect("intern");

    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(2),
            dst: Register::X(0),
        },
        Instruction::RemoveMessage,
        Instruction::Move {
            src: Operand::Literal(dreamvm_term::OffHeapTerm::detach(&Term::atom_indexed(
                ok_idx.clone(),
            ))),
            dst: Register::X(0),
        },
        Instruction::Return,
        Instruction::Label { n: 2 },
        Instruction::Wait { start: Label(1) },
    ];

    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    for (i, instr) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            label_offsets.insert(Label(*n), i);
        }
    }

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

/// Build a scheduler with default atom table and BIF table.
fn make_scheduler() -> Scheduler {
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    Scheduler::new(atom_table, bif_table)
}

/// Seed an application environment row in the named `ac_tab` owned by the
/// interpreted OTP application controller.
fn seed_application_env(sched: &mut Scheduler, app: &str, key: &str, value: Term) {
    sched.init_otp_ac_tab_ets();
    let atoms = sched.arc_atom_table();
    let caller = sched.test_resident_pids().into_iter().next().unwrap();
    let table = Term::atom_indexed(atoms.intern("ac_tab").unwrap());
    let row_key = Term::tuple3(
        Term::atom_indexed(atoms.intern("env").unwrap()),
        Term::atom_indexed(atoms.intern(app).unwrap()),
        Term::atom_indexed(atoms.intern(key).unwrap()),
    );
    sched
        .ets_registry()
        .read()
        .unwrap()
        .insert(&table, &caller, Term::tuple2(row_key, value))
        .unwrap();
}

fn seed_application_master(sched: &mut Scheduler, app: &str, master: &dreamvm_term::Pid) {
    sched.init_otp_ac_tab_ets();
    let atoms = sched.arc_atom_table();
    let caller = sched.test_resident_pids().into_iter().next().unwrap();
    let table = Term::atom_indexed(atoms.intern("ac_tab").unwrap());
    let row_key = Term::tuple2(
        Term::atom_indexed(atoms.intern("application_master").unwrap()),
        Term::atom_indexed(atoms.intern(app).unwrap()),
    );
    sched
        .ets_registry()
        .read()
        .unwrap()
        .insert(
            &table,
            &caller,
            Term::tuple2(row_key, Term::pid(master.clone())),
        )
        .unwrap();
}

// ---------------------------------------------------------------------------
// Test 1: begin_shutdown_drain sends shutdown to a registered app master;
//         the master exits normally after draining the signal.
// ---------------------------------------------------------------------------

#[test]
fn begin_shutdown_drain_exits_well_behaved_master() {
    let mut sched = make_scheduler();
    let (module, func_idx) = receive_any_module(sched.atom_table());

    // Spawn the app master process (it will park at receive).
    let master_pid = sched.spawn(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Enable trap_exit so the shutdown exit signal converts to an
    // {'EXIT', From, shutdown} mailbox message instead of killing the
    // process unconditionally.  OTP application masters use trap_exit.
    sched
        .test_with_resident_mut_preserving_membership(&master_pid, |process| {
            process.flags.trap_exit = true;
        })
        .expect("master must be resident");

    seed_application_master(&mut sched, "testapp", &master_pid);

    // Slot 1: the master parks at `receive` (no messages yet).
    let slot1 = sched.run_one();
    assert!(
        matches!(slot1, RunResult::Waiting(ref p) if p == &master_pid),
        "master must park on empty receive; got: {:?}",
        slot1
    );
    assert_eq!(
        sched
            .test_with_resident(&master_pid, |process| process.status.clone())
            .unwrap(),
        ProcessStatus::Waiting,
        "master must be Waiting before begin_shutdown_drain"
    );

    // Trigger teardown: enqueues exit(Master, shutdown) and wakes the master.
    sched.begin_shutdown_drain();

    // The master should now be Runnable (woken by the shutdown drain).
    assert_eq!(
        sched
            .test_with_resident(&master_pid, |process| process.status.clone())
            .unwrap(),
        ProcessStatus::Runnable,
        "master must be Runnable after begin_shutdown_drain woke it"
    );

    // Drive the drain loop until the master exits or a safety limit fires.
    // The master hits LoopRec, drains the shutdown Exit signal (trap_exit =
    // true converts it to {'EXIT', Controller, shutdown} in the mailbox),
    // then RemoveMessage + Return causes a normal exit.
    let mut exited = false;
    for _ in 0..32 {
        match sched.run_one() {
            RunResult::Exited(ref p, _, _) if p == &master_pid => {
                exited = true;
                break;
            }
            RunResult::Drained => break,
            RunResult::NodeTerminated(_) => break,
            _ => continue,
        }
    }

    assert!(
        exited || sched.is_resident_store_empty(),
        "master must have exited after begin_shutdown_drain + drain loop"
    );
    assert!(
        !sched.test_contains_resident(&master_pid),
        "master must be removed from resident storage after teardown"
    );
}

// ---------------------------------------------------------------------------
// Test 2: begin_shutdown_drain with no registered masters is a no-op.
//
// The scheduler always has a task-less runtime helper in the process
// Store, so `is_resident_store_empty()` is never true on a fresh scheduler.
// The observable effect of "no masters" is: the run lanes stay empty
// (no runnable tasks), so `run_one()` returns `Drained` immediately.
// ---------------------------------------------------------------------------

#[test]
fn begin_shutdown_drain_with_no_masters_is_noop() {
    let mut sched = make_scheduler();

    // No applications registered; the Store has no runnable residents.
    assert_eq!(
        sched.process_count(),
        0,
        "Store lanes must be empty before begin_shutdown_drain (runtime helper is not runnable)"
    );

    // Must not panic.
    sched.begin_shutdown_drain();

    // Store lanes stay empty because no masters were woken.
    assert_eq!(
        sched.process_count(),
        0,
        "Store lanes must still be empty after begin_shutdown_drain with no masters"
    );

    // run_one with no queued resident returns Drained immediately.
    assert!(
        matches!(sched.run_one(), RunResult::Drained),
        "scheduler with no runnable tasks must return Drained after begin_shutdown_drain"
    );
}

// ---------------------------------------------------------------------------
// Test 3: is_resident_store_empty reflects user process presence.
//
// A fresh scheduler holds the task-less runtime helper (spawned by
// `Scheduler::new`), so `is_resident_store_empty()` starts false. After the
// user process is spawned, runs, parks, and then dies, the Store still holds
// the runtime helper, so `is_resident_store_empty()` remains false.
// `process_count()` (queued BEAM residents) is the right signal for "no runnable
// work".
// ---------------------------------------------------------------------------

#[test]
fn is_resident_store_empty_false_for_fresh_scheduler() {
    let sched = make_scheduler();

    // The runtime helper is in the Store but not runnable; the Store
    // itself is not empty.
    assert!(
        !sched.is_resident_store_empty(),
        "fresh scheduler resident Store must NOT be empty (holds the runtime helper)"
    );

    // But the Store has nothing runnable.
    assert_eq!(
        sched.process_count(),
        0,
        "fresh scheduler run lanes must be empty"
    );
}

// ---------------------------------------------------------------------------
// Helper: build a minimal arity-1 module that discards its argument and
// returns `ok`.  Used as the `shutdown_func` target in hook tests.
//
// The function `run/1` accepts one argument (X[0]) and immediately returns
// `ok` without inspecting it -- matching the `catch M:F(Reason)` OTP call
// pattern where the return value is ignored.
// ---------------------------------------------------------------------------

fn noop_shutdown_func_module(atom_table: &AtomTable, mod_name: &str) -> (DreamModule, AtomIndex) {
    let name_idx = atom_table.intern(mod_name).expect("intern mod");
    let func_idx = atom_table.intern("run").expect("intern run");
    let ok_idx = atom_table.intern("ok").expect("intern ok");

    let instructions = vec![
        Instruction::Label { n: 1 },
        // X[0] holds the `shutdown` argument; discard it and return `ok`.
        Instruction::Move {
            src: Operand::Literal(dreamvm_term::OffHeapTerm::detach(&Term::atom_indexed(
                ok_idx,
            ))),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];

    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    for (i, instr) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            label_offsets.insert(Label(*n), i);
        }
    }

    let module = DreamModule::with_defaults(
        name_idx,
        vec![FunctionIr {
            name: func_idx.clone(),
            arity: 1,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );

    (module, func_idx)
}

// ---------------------------------------------------------------------------
// Test 4: `apply_kernel_shutdown_hooks` runs `shutdown_func` before the drain.
//
// When `kernel` env holds `shutdown_func = {my_shutdown_hook, run}`, the hook
// runner process is spawned, calls `run/1` with `shutdown`, and exits normally
// before the drain begins. After the call the Store lanes are empty (hook process
// has completed).
//
// OTP reference: `application_controller:terminate/2` lines 1264-1270
// (`lib/kernel/src/application_controller.erl`).
// ---------------------------------------------------------------------------

#[test]
fn apply_kernel_shutdown_hooks_runs_shutdown_func() {
    let mut sched = make_scheduler();

    // Build the shutdown_func target module and register it in the scheduler.
    let (module, _func_idx) = noop_shutdown_func_module(sched.atom_table(), "my_shutdown_hook");
    let mod_idx = module.name.clone();
    sched.register_module(std::sync::Arc::new(module));

    // Seed `kernel` env: `shutdown_func = {my_shutdown_hook, run}`.
    let atoms = sched.arc_atom_table();
    let value = Term::tuple2(
        Term::atom_indexed(mod_idx),
        Term::atom_indexed(atoms.intern("run").expect("intern")),
    );
    seed_application_env(&mut sched, "kernel", "shutdown_func", value);

    // No runnable processes before the hooks call.
    assert_eq!(
        sched.process_count(),
        0,
        "Store lanes must be empty before apply_kernel_shutdown_hooks"
    );

    // Apply hooks: must spawn and complete the shutdown_func process.
    let mut deadline = None::<u64>;
    sched.apply_kernel_shutdown_hooks(&mut deadline);

    // The hook process ran and exited; Store lanes are empty again.
    assert_eq!(
        sched.process_count(),
        0,
        "Store lanes must be empty after shutdown_func hook completes"
    );

    // `shutdown_timeout` was not set, so the deadline must remain None.
    assert_eq!(
        deadline, None,
        "shutdown_timeout not set; deadline must remain None"
    );
}

// ---------------------------------------------------------------------------
// Test 5: `apply_kernel_shutdown_hooks` overrides the deadline from
//          `shutdown_timeout` when no CLI `-shutdown_time` was given.
//
// When `kernel` env holds `shutdown_timeout = 50` and the caller passes
// `shutdown_time_ms = None` (no CLI value), the hook updates the deadline
// to `Some(50)`.  When the caller already has a CLI value (e.g. 200ms) the
// env value is ignored -- the CLI deadline wins.
//
// OTP reference: `application_controller:terminate/2` lines 1271-1274
// (`lib/kernel/src/application_controller.erl`).
// ---------------------------------------------------------------------------

#[test]
fn apply_kernel_shutdown_hooks_reads_shutdown_timeout() {
    let mut sched = make_scheduler();

    // Seed `kernel` env: `shutdown_timeout = 50`.
    seed_application_env(&mut sched, "kernel", "shutdown_timeout", Term::from(50i64));

    // Case A: no CLI value -- env value must be used.
    let mut deadline_a = None::<u64>;
    sched.apply_kernel_shutdown_hooks(&mut deadline_a);
    assert_eq!(
        deadline_a,
        Some(50),
        "shutdown_timeout=50 must set deadline to Some(50) when CLI value is None"
    );

    // Case B: CLI value already present -- env value must NOT override it.
    let mut deadline_b = Some(200_u64);
    sched.apply_kernel_shutdown_hooks(&mut deadline_b);
    assert_eq!(
        deadline_b,
        Some(200),
        "shutdown_timeout env must not override an existing CLI deadline"
    );
}

#[test]
fn explicit_shutdown_deadline_bounds_a_nonreturning_shutdown_func() {
    let mut sched = make_scheduler();
    let module_name = sched
        .atom_table()
        .intern("wedged_shutdown_hook")
        .expect("intern module");
    let run = sched.atom_table().intern("run").expect("intern run");
    // `Label(1); CallOnly Label(1)`: the self tail call a non-returning
    // `run(_) -> run(_).` compiles to. Reductions are charged per call, so the
    // tail call is what keeps this hook burning its slot budget instead of
    // running to the interpreter's step-count safety valve.
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::CallOnly {
            arity: 1,
            label: Label(1),
        },
    ];
    let mut labels = dreamvm_ir::LabelOffsets::new();
    labels.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        module_name.clone(),
        vec![FunctionIr {
            name: run.clone(),
            arity: 1,
            entry: Label(1),
        }],
        instructions,
        labels,
    );
    sched.register_module(std::sync::Arc::new(module));

    let value = Term::tuple2(Term::atom_indexed(module_name), Term::atom_indexed(run));
    seed_application_env(&mut sched, "kernel", "shutdown_func", value);

    let started = Instant::now();
    let mut timeout_ms = Some(2);
    assert!(
        !sched.apply_kernel_shutdown_hooks_bounded(&mut timeout_ms, started, 5_000),
        "a nonreturning shutdown_func must time out"
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "the explicit deadline must bound the hook's legacy slot budget"
    );
}
