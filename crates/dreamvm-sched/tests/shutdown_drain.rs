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
//!    `shutdown_func = {shutdown_drain_hooks, noop}`, `apply_kernel_shutdown_hooks`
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
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::lower;
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::AtomIndex;
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

fn on_beam_stack(name: &'static str, run: fn()) {
    std::thread::Builder::new()
        .name(name.into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(run)
        .expect("spawn production-sized shutdown driver")
        .join()
        .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
}

/// Activate the existing receive-any fixture used for a trapped master.
fn receive_any_module(
    scheduler: &mut Scheduler,
) -> (std::sync::Arc<ActivatedExecutionModule>, AtomIndex) {
    let (module, _) = load_shutdown_fixture(scheduler, "signal_drain_sites");
    let function = scheduler
        .atom_table()
        .intern("receive_any")
        .expect("receive entry");
    (module, function)
}

fn load_shutdown_fixture(
    scheduler: &mut Scheduler,
    fixture: &str,
) -> (std::sync::Arc<ActivatedExecutionModule>, AtomIndex) {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture))
        .expect("parse real shutdown fixture");
    let module = lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
        .expect("lower real shutdown fixture");
    let name = scheduler
        .atom_table()
        .intern(
            module
                .atom(module.name)
                .expect("portable module name")
                .as_str(),
        )
        .expect("module atom in this VM");
    let owner = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact shutdown fixture");
    (owner, name)
}

/// Build a scheduler with default atom table and BIF table.
fn make_scheduler() -> Scheduler {
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    Scheduler::new(atom_table, bif_table).expect("qualified test VM clock")
}

/// Seed an application environment row in the named `ac_tab` owned by the
/// interpreted OTP application controller.
enum ShutdownEnvValue {
    Mfa(AtomIndex, AtomIndex),
    Timeout(i64),
}

fn seed_application_env(sched: &mut Scheduler, app: &str, key: &str, value: ShutdownEnvValue) {
    use dreamvm_gc::Rootset;
    use dreamvm_term::{OwnedTermRolePath, PreparedTermBuildPlan, TermBuildRootMap};
    sched.init_otp_ac_tab_ets();
    let atoms = sched.arc_atom_table();
    let app = atoms.intern(app).expect("application atom");
    let key_atom = atoms.intern(key).expect("environment key atom");
    let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
        let env = builder.atom(erly_symbols::Atom::known("env"))?;
        let app = builder.atom(app.atom().clone())?;
        let key = builder.atom(key_atom.atom().clone())?;
        let row_key = builder.tuple(&[env, app, key])?;
        let value = match value {
            ShutdownEnvValue::Mfa(module, function) => {
                let module = builder.atom(module.atom().clone())?;
                let function = builder.atom(function.atom().clone())?;
                builder.tuple(&[module, function])?
            }
            ShutdownEnvValue::Timeout(ms) => builder.small(ms)?,
        };
        let row = builder.tuple(&[row_key, value])?;
        builder.select_result(row)
    })
    .expect("fixed environment row plan");
    let mut detach_retirement = None;
    let (hash, detached_row) = sched.test_with_resident_ops(|residents| {
        residents.with_term_domain_lease(|lease| {
            let mut heap =
                dreamvm_gc::ProcessHeap::new_in_term_domain(lease).expect("private row heap");
            heap.with_term_scope(|mut scope| {
                let commit = scope
                    .prepare_term_build(
                        lease,
                        plan,
                        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                            .unwrap(),
                        |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                        |_| Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0)),
                    )
                    .unwrap()
                    .build()
                    .unwrap();
                let (built, _, _, incident) = commit.into_parts();
                assert!(!incident);
                let mut word = scope.nil();
                built.publish_into(&mut word);
                let hash = scope
                    .with_term_ref(word, |row| {
                        row.with_tuple_element(0, |key| key.exact_hash())
                    })
                    .unwrap()
                    .unwrap()
                    .unwrap()
                    .unwrap();
                let row = scope.detach_owned_term(lease, word, &mut detach_retirement);
                (hash, row)
            })
        })
    });
    if let Some(cancellation) = detach_retirement {
        cancellation
            .retire()
            .expect("environment row detach cancellation retires after resident access");
    }
    let row = detached_row
        .result
        .expect("environment row detaches into an owned source");
    let key = row
        .clone()
        .select_same_backing_roles(Box::new([OwnedTermRolePath::root()
            .tuple_field(0)
            .unwrap()]))
        .unwrap_or_else(|_| panic!("environment key projection"))
        .into_roles()
        .into_iter()
        .next()
        .unwrap();
    let registry = &sched.arc_environment().resident_ets_registry;
    let dreamvm_ets::ResidentEtsTableLookup::Live(table) =
        registry.resolve_name(&erly_symbols::Atom::known("ac_tab"))
    else {
        panic!("isolated application table exists");
    };
    let table = table.hash().expect("ac_tab is a set");
    let route = table.snapshot().query(hash).expect("query exact row hash");
    assert_eq!(
        route.candidate_count(),
        0,
        "new fixture environment key has no collision"
    );
    let mutation = route
        .prepare_missing_insert(key, vec![row], 0)
        .unwrap_or_else(|_| panic!("prepare environment row"));
    table
        .commit(mutation)
        .unwrap_or_else(|_| panic!("publish environment row"));
}

fn seed_application_master(sched: &mut Scheduler, _app: &str, master: &dreamvm_term::Pid) {
    sched
        .test_seed_application_master(master.clone())
        .expect("publish application master row");
}

// ---------------------------------------------------------------------------
// Test 1: begin_shutdown_drain sends shutdown to a registered app master;
//         the master exits normally after draining the signal.
// ---------------------------------------------------------------------------

#[test]
fn begin_shutdown_drain_exits_well_behaved_master() {
    on_beam_stack(
        "begin_shutdown_drain_exits_well_behaved_master",
        begin_shutdown_drain_exits_well_behaved_master_on_beam_stack,
    );
}

fn begin_shutdown_drain_exits_well_behaved_master_on_beam_stack() {
    let mut sched = make_scheduler();
    let (module, func_idx) = receive_any_module(&mut sched);

    // Spawn the app master process (it will park at receive).
    let master_pid = sched.spawn_activated_module(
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

    // Enqueue admits the exact owner Action. The selected owner materializes
    // the EXIT and publishes its wake on the next driver turn; publication
    // itself does not mutate the parked process into Runnable.
    assert_eq!(
        sched.test_with_resident(&master_pid, |process| (
            process.status.clone(),
            process.pending_signal_len()
        )),
        Some((ProcessStatus::Waiting, 1)),
        "shutdown is accepted exactly once before its owner folds the signal"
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
// The real fixture function `noop/1` accepts one argument (X[0]) and immediately returns
// `ok` without inspecting it -- matching the `catch M:F(Reason)` OTP call
// pattern where the return value is ignored.
// ---------------------------------------------------------------------------

fn noop_shutdown_func_module(
    scheduler: &mut Scheduler,
) -> (std::sync::Arc<ActivatedExecutionModule>, AtomIndex) {
    load_shutdown_fixture(scheduler, "shutdown_drain_hooks")
}

// ---------------------------------------------------------------------------
// Test 4: `apply_kernel_shutdown_hooks` runs `shutdown_func` before the drain.
//
// When `kernel` env holds `shutdown_func = {shutdown_drain_hooks, noop}`, the hook
// runner process is spawned, calls `noop/1` with `shutdown`, and exits normally
// before the drain begins. After the call the Store lanes are empty (hook process
// has completed).
//
// OTP reference: `application_controller:terminate/2` lines 1264-1270
// (`lib/kernel/src/application_controller.erl`).
// ---------------------------------------------------------------------------

#[test]
fn apply_kernel_shutdown_hooks_runs_shutdown_func() {
    on_beam_stack(
        "apply_kernel_shutdown_hooks_runs_shutdown_func",
        apply_kernel_shutdown_hooks_runs_shutdown_func_on_beam_stack,
    );
}

fn apply_kernel_shutdown_hooks_runs_shutdown_func_on_beam_stack() {
    let mut sched = make_scheduler();

    // Activate the committed shutdown_func target fixture in the scheduler.
    let (_module, mod_idx) = noop_shutdown_func_module(&mut sched);

    // Seed `kernel` env: `shutdown_func = {shutdown_drain_hooks, noop}`.
    let atoms = sched.arc_atom_table();
    let value = ShutdownEnvValue::Mfa(mod_idx, atoms.intern("noop").expect("intern"));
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
    seed_application_env(
        &mut sched,
        "kernel",
        "shutdown_timeout",
        ShutdownEnvValue::Timeout(50),
    );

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
    on_beam_stack(
        "explicit_shutdown_deadline_bounds_a_nonreturning_shutdown_func",
        explicit_shutdown_deadline_bounds_a_nonreturning_shutdown_func_on_beam_stack,
    );
}

fn explicit_shutdown_deadline_bounds_a_nonreturning_shutdown_func_on_beam_stack() {
    let mut sched = make_scheduler();
    let (_owner, module_name) = load_shutdown_fixture(&mut sched, "shutdown_drain_hooks");
    let run = sched.atom_table().intern("wedged").expect("wedged hook");

    let value = ShutdownEnvValue::Mfa(module_name, run);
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
