//! `soft_purge` / `check_process_code` live-frame correctness oracle
//! (ADR 0016 and `docs/design/observability/observability-o4-introspection.md`).
//!
//! # What this proves (the Phoenix-rolling-reload correctness fix)
//!
//! After a hot reload demotes a module's current generation to `old`, a process
//! still parked WITH a live frame in the OLD instance must keep
//! `code:soft_purge/1` from succeeding. OTP's contract (verified against the
//! `mise.toml`-pinned OTP 29.0.5, and against `beam_bif_load.c::check_process_code`)
//! is:
//!
//! ```text
//! code:soft_purge(Mod) -> false   while any process holds a live old frame
//! code:soft_purge(Mod) -> true    once no process does (old generation dropped)
//! ```
//!
//! A `spawn_intent` proxy can return `true` while a long-running process still
//! holds old-code frames, dropping the old generation under live code. DREAM
//! instead uses a per-process `is_CP` frame scan, served by each process through
//! the introspection protocol and collected by the interpreter-layer purge
//! orchestrator.
//!
//! # The scenario (staged in Rust; the BIF call runs through the real path)
//!
//! 1. Load v1 of `purge_live_frame` as the current generation -- the SAME `Arc`
//!    into the scheduler's dispatch table (so a spawned process's frames hold
//!    it) and the code server (so it is the registry's `curr`).
//! 2. Spawn `worker/0`, which descends a frame and parks in `park/0`'s
//!    `receive`. While suspended it holds two live continuation pointers into
//!    the v1 instance.
//! 3. Reload: load a fresh v2 `Arc` -> the registry demotes v1 to `old`. The
//!    parked worker's frames now point into the OLD instance.
//! 4. A driver process calls `code:soft_purge(purge_live_frame)`. The real BIF
//!    routes through the purge orchestrator: it fans the `check_process_code`
//!    scan out to every process, the parked worker self-reports `true` (it holds
//!    a v1 = `entry.old` frame), and the orchestrator returns `false` (refuse).
//!    => ASSERT `false`. This is the correctness proof.
//! 5. Release the worker (`stop`) so it returns out of the old frames and exits.
//!    A second driver calls `code:soft_purge` again: no process holds an old
//!    frame, so it returns `true` and the old generation is dropped.
//!    => ASSERT `true`, and the old generation is gone.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use erly_etf::Term;

fn send_atom(sched: &mut Scheduler, target: &dreamvm_term::Pid, atom: Term) -> bool {
    let function = sched.atom_table().intern("stop").expect("cohort label");
    let mut cohort = sched
        .prepare_selected_direct_entry(function, &[atom])
        .expect("prepare owned atom");
    let message = cohort.args.pop().expect("one atom");
    sched.test_deliver_owned_message(target, message)
}

/// Lower the `purge_live_frame` fixture into a fresh `DreamModule`. A fresh
/// lowering each call yields a distinct `Arc` so the two generations are
/// genuinely different objects. This makes the `Arc::ptr_eq` "into the OLD
/// instance" test meaningful.
fn selected_bifs() -> BifTable {
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    bifs
}

fn activate_cpc_wrappers(scheduler: &mut Scheduler) {
    for name in ["otp/erlang", "otp/erts_internal"] {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("parse pinned CPC wrapper");
        let module = lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
            .expect("lower CPC wrapper");
        scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate CPC wrapper");
    }
}

fn lower_fixture(_atom_table: &AtomTable, bif_table: &BifTable) -> DreamModule {
    let bytes = dreamvm_test_fixtures::fixture_bytes("purge_live_frame");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse purge_live_frame.beam");
    lower(&repr, bif_table).expect("lower module")
}

/// Run `run_one` until the registered worker (`purge_live_frame_worker`) exists
/// and is parked (`Waiting`) in its `receive`. Returns its pid. Panics after a
/// bounded number of slots.
fn run_until_registered_process_parked(
    sched: &mut Scheduler,
    registered_name: &str,
) -> dreamvm_term::Pid {
    let name = sched
        .atom_table()
        .intern(registered_name)
        .expect("intern registered process name");
    for _ in 0..2_000 {
        if let Some(dreamvm_process::RegName::Pid(pid)) =
            sched.test_with_resident_ops(|residents| residents.whereis_name(&name))
        {
            let parked = sched
                .test_with_resident(&pid, |process| process.status == ProcessStatus::Waiting)
                .unwrap_or(false);
            if parked {
                return pid;
            }
        }
        if let RunResult::NodeTerminated(r) = sched.run_one() {
            panic!("node terminated before park: {r:?}");
        }
    }
    panic!("registered process did not reach the parked (Waiting) state within 2,000 slots");
}

/// Run `run_one` until `driver` exits, returning its exit value (the
/// `code:soft_purge` verdict).
fn run_until_exit(sched: &mut Scheduler, driver: &dreamvm_term::Pid) -> Term {
    let mut consecutive_drains = 0;
    for _ in 0..5_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if &pid == driver => {
                return dreamvm_etf::owned_to_etf(value).expect("project purge result");
            }
            RunResult::Exception(pid, err) if &pid == driver => {
                panic!("soft_purge driver raised: {err:?}")
            }
            RunResult::NodeTerminated(r) => panic!("node terminated: {r:?}"),
            RunResult::Drained => {
                consecutive_drains += 1;
                if consecutive_drains >= 200 {
                    panic!("scheduler drained 200 times without the driver exiting");
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            _ => consecutive_drains = 0,
        }
    }
    panic!("soft_purge driver did not exit within 5_000 slots");
}

/// Spawn `purge_live_frame:check(Mod)` and drive it to its exit value (the
/// `code:soft_purge/1` boolean verdict).
fn run_soft_purge_driver(
    sched: &mut Scheduler,
    module: &Arc<ActivatedExecutionModule>,
    mod_atom: Term,
) -> Term {
    let check_fn = sched.atom_table().intern("check").expect("intern check");
    let entry = sched
        .prepare_selected_direct_entry(check_fn, &[mod_atom])
        .expect("prepare purge driver");
    let driver = sched.spawn_activated_module(Arc::clone(module), entry, SpawnOpts::default());
    run_until_exit(sched, &driver)
}

/// Spawn `purge_live_frame:check_cpc(Pid, Mod)` and drive it to its exit value
/// (the `erlang:check_process_code/2` boolean verdict for `Pid`).
fn run_check_process_code_driver(
    sched: &mut Scheduler,
    module: &Arc<ActivatedExecutionModule>,
    target: &dreamvm_term::Pid,
    mod_atom: Term,
) -> Term {
    let cpc_fn = sched
        .atom_table()
        .intern("check_cpc")
        .expect("intern check_cpc");
    let entry = sched
        .prepare_selected_direct_entry(cpc_fn, &[Term::Pid(target.to_erly()), mod_atom])
        .expect("prepare purge driver");
    let driver = sched.spawn_activated_module(Arc::clone(module), entry, SpawnOpts::default());
    run_until_exit(sched, &driver)
}

/// Spawn `purge_live_frame:do_purge(Mod)` and drive it to its exit value (the
/// `code:purge/1` boolean verdict: `true` iff a process was killed).
fn run_purge_driver(
    sched: &mut Scheduler,
    module: &Arc<ActivatedExecutionModule>,
    mod_atom: Term,
) -> Term {
    let purge_fn = sched
        .atom_table()
        .intern("do_purge")
        .expect("intern do_purge");
    let entry = sched
        .prepare_selected_direct_entry(purge_fn, &[mod_atom])
        .expect("prepare purge driver");
    let driver = sched.spawn_activated_module(Arc::clone(module), entry, SpawnOpts::default());
    run_until_exit(sched, &driver)
}

fn atom_str(term: &Term) -> Option<String> {
    match term {
        Term::Atom(atom) => Some(atom.as_str().to_string()),
        _ => None,
    }
}

/// Stage a two-version upgrade with one named process parked in v1. The
/// bootstrap function spawns through the BEAM module registry so that process
/// holds the same Arc the code server later demotes to `old`.
fn stage_two_version_with_parked_old_process(
    bootstrap_name: &str,
    registered_name: &str,
) -> (
    Scheduler,
    Arc<ActivatedExecutionModule>,
    dreamvm_term::AtomIndex,
    dreamvm_term::Pid,
) {
    let atom_table = AtomTable::default();
    let bif_table = selected_bifs();

    let module_v1 = lower_fixture(&atom_table, &bif_table);
    let module_name = module_v1.module_name().clone();

    let mut sched = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");
    activate_cpc_wrappers(&mut sched);
    let arc_v1 = sched
        .activate_portable_module(Arc::new(module_v1))
        .expect("v1 activation must publish callable and dispatch authority");
    let mod_name = sched
        .atom_table()
        .existing(module_name.as_str())
        .expect("v1 activation admits the module atom");

    let bootstrap_fn = sched
        .atom_table()
        .intern(bootstrap_name)
        .expect("intern bootstrap");
    let _bootstrap = sched.spawn_activated_module(
        Arc::clone(&arc_v1),
        EntryPoint {
            function: bootstrap_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let worker = run_until_registered_process_parked(&mut sched, registered_name);

    // Reload a fresh v2 Arc -> registry demotes v1 to `old`.
    let module_v2 = {
        let bytes = dreamvm_test_fixtures::fixture_bytes("purge_live_frame");
        let repr = dreamvm_loader::parse_beam(bytes).expect("parse v2");
        lower(&repr, &selected_bifs()).expect("lower v2")
    };
    let arc_v2 = sched
        .activate_portable_module(Arc::new(module_v2))
        .expect("joined v2 activation must demote v1");
    {
        let cs = sched.code_server();
        let entry = cs.entry(&module_name).expect("module entry");
        assert!(
            std::ptr::eq(
                entry.current_module().expect("current generation"),
                Arc::as_ref(&arc_v2),
            ),
            "joined dispatch and CodeServer current must retain the exact v2 Arc"
        );
        assert!(
            std::ptr::eq(
                entry.old_module().expect("old generation"),
                Arc::as_ref(&arc_v1),
            ),
            "the old generation must be the exact v1 Arc the worker parked in"
        );
    }

    (sched, arc_v2, mod_name, worker)
}

fn stage_two_version_with_parked_old_worker() -> (
    Scheduler,
    Arc<ActivatedExecutionModule>,
    dreamvm_term::AtomIndex,
    dreamvm_term::Pid,
) {
    stage_two_version_with_parked_old_process("bootstrap", "purge_live_frame_worker")
}

/// Send `stop` to the parked worker and drive until it exits the old frames.
fn release_and_drain_worker(sched: &mut Scheduler, worker: &dreamvm_term::Pid) {
    let stop = sched.atom_table().intern("stop").expect("intern stop");
    let stop_term = Term::Atom(stop.atom().clone());
    assert!(
        send_atom(sched, worker, stop_term),
        "worker must still be alive"
    );
    sched.wake_for_signal(worker.clone());
    for _ in 0..2_000 {
        if !sched.test_contains_resident(worker) {
            break;
        }
        if let RunResult::NodeTerminated(r) = sched.run_one() {
            panic!("node terminated draining worker: {r:?}");
        }
    }
    assert!(
        !sched.test_contains_resident(worker),
        "worker must have exited after `stop`"
    );
}

#[test]
fn soft_purge_refuses_while_a_live_old_frame_exists_then_succeeds() {
    let (mut sched, driver_module, mod_name, worker) = stage_two_version_with_parked_old_worker();
    let mod_atom = Term::Atom(mod_name.atom().clone());

    // --- THE PROOF: soft_purge must REFUSE (`false`) while the worker holds a
    //         live frame in the old instance. ---
    let verdict_refuse = run_soft_purge_driver(&mut sched, &driver_module, mod_atom.clone());
    assert_eq!(
        atom_str(&verdict_refuse).as_deref(),
        Some("false"),
        "soft_purge MUST return false while a parked process holds a live old \
         frame (OTP 29.0.5 contract; the Phoenix-rolling-reload correctness fix)"
    );
    // The old generation must be RETAINED on a refused soft_purge.
    assert!(
        sched
            .code_server()
            .entry(mod_name.atom())
            .unwrap()
            .old_module()
            .is_some(),
        "old generation must be retained when soft_purge refuses"
    );

    // --- Release the worker so it returns out of the old frames and exits. ---
    let stop = sched.atom_table().intern("stop").expect("intern stop");
    let stop_term = Term::Atom(stop.atom().clone());
    assert!(
        send_atom(&mut sched, &worker, stop_term),
        "worker must still be alive"
    );
    sched.wake_for_signal(worker.clone());
    // Drive until the worker has exited (no longer in the table).
    for _ in 0..2_000 {
        if !sched.test_contains_resident(&worker) {
            break;
        }
        if let RunResult::NodeTerminated(r) = sched.run_one() {
            panic!("node terminated draining worker: {r:?}");
        }
    }
    assert!(
        !sched.test_contains_resident(&worker),
        "worker must have exited after `stop`"
    );

    // --- soft_purge must now SUCCEED (`true`): no process holds an old frame. ---
    let verdict_ok = run_soft_purge_driver(&mut sched, &driver_module, mod_atom);
    assert_eq!(
        atom_str(&verdict_ok).as_deref(),
        Some("true"),
        "soft_purge MUST return true once no process holds a live old frame"
    );
    // The old generation must be DROPPED on a successful soft_purge.
    assert!(
        sched
            .code_server()
            .entry(mod_name.atom())
            .unwrap()
            .old_module()
            .is_none(),
        "old generation must be dropped after a successful soft_purge"
    );
}

/// `erlang:check_process_code(Pid, Module)` must detect a process holding a
/// live frame in the OLD instance of `Module` (the relup `load`/`purge`
/// pre-flight surface). Returning `false` unconditionally would silently
/// diverge from BEAM behavior.
///
/// OTP 29.0.5 contract (`beam_bif_load.c::erts_check_process_code`):
/// - a process WITH a live old-instance frame -> `true`
/// - once it returns out of the old frames and exits -> `false`
/// - the calling process itself (no old frame) -> `false`
#[test]
fn check_process_code_detects_a_process_holding_a_live_old_frame() {
    let (mut sched, driver_module, mod_name, worker) = stage_two_version_with_parked_old_worker();
    let mod_atom = Term::Atom(mod_name.atom().clone());
    let before_scan = sched
        .test_with_resident(&worker, |process| process.reductions)
        .expect("parked worker remains live");

    // THE PROOF: the parked worker holds a v1 (= entry.old) frame -> true.
    let verdict_old =
        run_check_process_code_driver(&mut sched, &driver_module, &worker, mod_atom.clone());
    assert_eq!(
        atom_str(&verdict_old).as_deref(),
        Some("true"),
        "check_process_code MUST return true while the target holds a live frame \
         in the OLD instance (OTP 29.0.5; the relup pre-flight contract)"
    );
    let after_scan = sched
        .test_with_resident(&worker, |process| process.reductions)
        .expect("scan does not wake or terminate the parked worker");
    assert!(
        after_scan > before_scan,
        "the target that walks its old-code frames must pay the CPC reductions: \
         before={before_scan}, after={after_scan}"
    );

    // Release the worker so it returns out of the old frames and exits.
    release_and_drain_worker(&mut sched, &worker);

    // A fresh worker spawned now would run the CURRENT generation, not old. But
    // the released worker is gone; checking a DEAD pid must return false
    // (OTP `!rp`). Reuse the (now-exited) worker pid.
    let verdict_dead = run_check_process_code_driver(&mut sched, &driver_module, &worker, mod_atom);
    assert_eq!(
        atom_str(&verdict_dead).as_deref(),
        Some("false"),
        "check_process_code MUST return false for a dead/unknown target (OTP !rp)"
    );
}

/// `code:purge(Module)` must kill processes still running old code and
/// drop the old generation, returning `true` iff a process was killed.
///
/// OTP 29.0.5 contract (`code.erl::purge/1`): "Returns true if successful and
/// any process is needed to be killed, otherwise false." The brutal purge is
/// the relup `remove` / `purge` instruction's teeth -- distinct from
/// `soft_purge`, which refuses rather than kills.
#[test]
fn purge_kills_the_process_running_old_code_and_drops_the_old_generation() {
    let (mut sched, driver_module, mod_name, worker) = stage_two_version_with_parked_old_worker();
    let mod_atom = Term::Atom(mod_name.atom().clone());

    // The parked worker holds a live old-instance frame, so purge must KILL it
    // and return `true`.
    let verdict = run_purge_driver(&mut sched, &driver_module, mod_atom);
    assert_eq!(
        atom_str(&verdict).as_deref(),
        Some("true"),
        "purge MUST return true when it killed a process running old code"
    );

    // The old generation must be dropped after the brutal purge.
    assert!(
        sched
            .code_server()
            .entry(mod_name.atom())
            .unwrap()
            .old_module()
            .is_none(),
        "old generation must be dropped after code:purge/1"
    );

    // The killed worker must no longer be alive: drive a few slots to let the
    // queued kill signal deliver, then assert it is gone.
    for _ in 0..2_000 {
        if !sched.test_contains_resident(&worker) {
            break;
        }
        if let RunResult::NodeTerminated(r) = sched.run_one() {
            panic!("node terminated draining killed worker: {r:?}");
        }
    }
    assert!(
        !sched.test_contains_resident(&worker),
        "the worker running old code must have been killed by code:purge/1"
    );
}

/// A hard purge includes the calling process in its holder set. This needs a
/// process spawned through the v1 module registry before reload: a direct Rust
/// `Scheduler::spawn` wraps a fresh module Arc and would not be the exact old
/// generation that `check_process_code` compares by identity.
#[test]
fn purge_kills_the_caller_when_the_caller_is_running_old_code() {
    let (mut sched, _module_v1, mod_name, self_purger) = stage_two_version_with_parked_old_process(
        "bootstrap_self_purger",
        "purge_live_frame_self_purger",
    );

    let purge = sched.atom_table().intern("purge").expect("intern purge");
    assert!(
        send_atom(&mut sched, &self_purger, Term::Atom(purge.atom().clone())),
        "the old-generation self-purger must still be alive"
    );
    sched.wake_for_signal(self_purger.clone());

    for _ in 0..5_000 {
        if !sched.test_contains_resident(&self_purger) {
            break;
        }
        if let RunResult::NodeTerminated(reason) = sched.run_one() {
            panic!("node terminated while self-purger drained its kill: {reason:?}");
        }
    }

    assert!(
        !sched.test_contains_resident(&self_purger),
        "a caller running the exact old generation must not survive hard purge"
    );
    assert!(
        sched
            .code_server()
            .entry(mod_name.atom())
            .expect("module entry")
            .old_module()
            .is_none(),
        "hard purge must still remove the old generation after killing its caller"
    );
}
