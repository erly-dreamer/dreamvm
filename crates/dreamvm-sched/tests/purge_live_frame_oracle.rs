//! `soft_purge` / `check_process_code` live-frame correctness oracle
//! (observability O4d, ADR 0016 / `docs/design/observability-o4-introspection.md`).
//!
//! # What this proves (the Phoenix-rolling-reload correctness fix)
//!
//! After a hot reload demotes a module's current generation to `old`, a process
//! still parked WITH a live frame in the OLD instance must keep
//! `code:soft_purge/1` from succeeding. OTP's contract (verified against the
//! `mise.toml`-pinned OTP 29.0.1, and against `beam_bif_load.c::check_process_code`)
//! is:
//!
//! ```text
//! code:soft_purge(Mod) -> false   while any process holds a live old frame
//! code:soft_purge(Mod) -> true    once no process does (old generation dropped)
//! ```
//!
//! The prior DREAM `spawn_intent` proxy was a FALSE NEGATIVE: it returned `true`
//! while a long-running process still held old-code frames, dropping the old
//! generation under live code (silently breaking Phoenix rolling reload, `meck`,
//! and `cover`). O4d replaces it with a real per-process `is_CP` frame scan --
//! self-served at each process's next slot via the O4a introspection substrate,
//! fanned out and collected by the interpreter-layer purge orchestrator.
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
//!    routes through the O4d orchestrator: it fans the `check_process_code`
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
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{ReprView, Term};

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Lower the `purge_live_frame` fixture into a fresh `DreamModule` + its raw
/// `ModuleRepr` (the code server needs both). A fresh lowering each call yields
/// a distinct `Arc` so the two generations are genuinely different objects --
/// the `Arc::ptr_eq` "into the OLD instance" test is meaningful.
fn lower_fixture(
    atom_table: &AtomTable,
    bif_table: &BifTable,
) -> (DreamModule, Arc<dreamvm_loader::ModuleRepr>) {
    let bytes = dreamvm_test_fixtures::fixture_bytes("purge_live_frame");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse purge_live_frame.beam");
    let module = lower(&repr, &TableLowerer(atom_table), bif_table).expect("lower module");
    (module, Arc::new(repr))
}

/// Run `run_one` until the registered worker (`purge_live_frame_worker`) exists
/// and is parked (`Waiting`) in its `receive`. Returns its pid. Panics after a
/// bounded number of slots.
fn run_until_registered_process_parked(
    sched: &mut Scheduler,
    registered_name: &str,
) -> erly_symbols::Pid {
    let name = sched
        .atom_table()
        .intern(registered_name)
        .expect("intern registered process name");
    for _ in 0..2_000 {
        if let Some(dreamvm_process::RegName::Pid(pid)) = sched.process_table().whereis_name(&name)
        {
            let parked = sched
                .process_table()
                .get(&pid)
                .map(|p| p.status == ProcessStatus::Waiting)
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
fn run_until_exit(sched: &mut Scheduler, driver: &erly_symbols::Pid) -> Term {
    let mut consecutive_drains = 0;
    for _ in 0..5_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if &pid == driver => return value,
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
fn run_soft_purge_driver(sched: &mut Scheduler, module: &DreamModule, mod_atom: Term) -> Term {
    let check_fn = sched.atom_table().intern("check").expect("intern check");
    let driver = sched.spawn(
        module.clone(),
        EntryPoint {
            function: check_fn,
            args: vec![mod_atom],
        },
        SpawnOpts::default(),
    );
    run_until_exit(sched, &driver)
}

/// Spawn `purge_live_frame:check_cpc(Pid, Mod)` and drive it to its exit value
/// (the `erlang:check_process_code/2` boolean verdict for `Pid`).
fn run_check_process_code_driver(
    sched: &mut Scheduler,
    module: &DreamModule,
    target: &erly_symbols::Pid,
    mod_atom: Term,
) -> Term {
    let cpc_fn = sched
        .atom_table()
        .intern("check_cpc")
        .expect("intern check_cpc");
    let driver = sched.spawn(
        module.clone(),
        EntryPoint {
            function: cpc_fn,
            args: vec![Term::pid(dreamvm_term::Pid::new(target.clone())), mod_atom],
        },
        SpawnOpts::default(),
    );
    run_until_exit(sched, &driver)
}

/// Spawn `purge_live_frame:do_purge(Mod)` and drive it to its exit value (the
/// `code:purge/1` boolean verdict: `true` iff a process was killed).
fn run_purge_driver(sched: &mut Scheduler, module: &DreamModule, mod_atom: Term) -> Term {
    let purge_fn = sched
        .atom_table()
        .intern("do_purge")
        .expect("intern do_purge");
    let driver = sched.spawn(
        module.clone(),
        EntryPoint {
            function: purge_fn,
            args: vec![mod_atom],
        },
        SpawnOpts::default(),
    );
    run_until_exit(sched, &driver)
}

fn atom_str(term: &Term) -> Option<String> {
    match term.view() {
        ReprView::Atom(idx) => Some(idx.atom().as_str().to_string()),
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
    DreamModule,
    dreamvm_term::AtomIndex,
    erly_symbols::Pid,
) {
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();

    let (module_v1, repr_v1) = lower_fixture(&atom_table, &bif_table);
    let mod_name = module_v1.name.clone();

    let mut sched = Scheduler::new(atom_table, bif_table);
    let arc_v1 = Arc::new(module_v1.clone());
    sched.register_module(Arc::clone(&arc_v1));
    sched
        .code_server()
        .load_module(Arc::clone(&arc_v1), repr_v1);

    let bootstrap_fn = sched
        .atom_table()
        .intern(bootstrap_name)
        .expect("intern bootstrap");
    let _bootstrap = sched.spawn(
        module_v1.clone(),
        EntryPoint {
            function: bootstrap_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let worker = run_until_registered_process_parked(&mut sched, registered_name);

    // Reload a fresh v2 Arc -> registry demotes v1 to `old`.
    let (module_v2, repr_v2) = {
        let bytes = dreamvm_test_fixtures::fixture_bytes("purge_live_frame");
        let repr = dreamvm_loader::parse_beam(bytes).expect("parse v2");
        let m =
            lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower v2");
        (m, Arc::new(repr))
    };
    {
        let mut cs = sched.code_server();
        let result = cs.load_module(Arc::new(module_v2), repr_v2);
        assert_eq!(
            result,
            dreamvm_code_server::LoadResult::Upgraded,
            "second load must demote v1 to the old generation"
        );
        assert!(
            Arc::ptr_eq(
                cs.entry(mod_name.atom()).unwrap().old.as_ref().unwrap(),
                &arc_v1
            ),
            "the old generation must be the exact v1 Arc the worker parked in"
        );
    }

    (sched, module_v1, mod_name, worker)
}

fn stage_two_version_with_parked_old_worker() -> (
    Scheduler,
    DreamModule,
    dreamvm_term::AtomIndex,
    erly_symbols::Pid,
) {
    stage_two_version_with_parked_old_process("bootstrap", "purge_live_frame_worker")
}

/// Send `stop` to the parked worker and drive until it exits the old frames.
fn release_and_drain_worker(sched: &mut Scheduler, worker: &erly_symbols::Pid) {
    {
        let stop = sched.atom_table().intern("stop").expect("intern stop");
        let stop_term = Term::atom_indexed(stop);
        let pt = sched.process_table_mut();
        assert!(pt.send(worker, stop_term), "worker must still be alive");
    }
    sched.wake_for_signal(worker.clone());
    for _ in 0..2_000 {
        if sched.process_table().get(worker).is_none() {
            break;
        }
        if let RunResult::NodeTerminated(r) = sched.run_one() {
            panic!("node terminated draining worker: {r:?}");
        }
    }
    assert!(
        sched.process_table().get(worker).is_none(),
        "worker must have exited after `stop`"
    );
}

#[test]
fn soft_purge_refuses_while_a_live_old_frame_exists_then_succeeds() {
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();

    // --- v1: the generation the worker parks in. Same Arc into BOTH the
    //         scheduler dispatch table and the code server, so the worker's
    //         frames and the registry `curr` are the SAME object. ---
    let (module_v1, repr_v1) = lower_fixture(&atom_table, &bif_table);
    let mod_name = module_v1.name.clone();

    let mut sched = Scheduler::new(atom_table, bif_table);
    let arc_v1 = Arc::new(module_v1.clone());
    sched.register_module(Arc::clone(&arc_v1));
    sched
        .code_server()
        .load_module(Arc::clone(&arc_v1), repr_v1);

    let mod_atom = Term::atom_indexed(mod_name.clone());

    // --- Spawn `bootstrap/0`, which BEAM-spawns the worker via `spawn/3`. The
    //         BEAM spawn path resolves THIS module from the scheduler dispatch
    //         table (`register_module`'s Arc = the code server's `curr`), so the
    //         worker's frames hold the exact Arc that becomes `entry.old` after
    //         the reload -- the `Arc::ptr_eq` "into the OLD instance" test is
    //         meaningful. (The direct `Scheduler::spawn` API wraps a fresh Arc,
    //         which would NOT share identity with the code server's generation.)
    //         bootstrap exits normally, leaving the registered worker as the sole
    //         old-frame holder. ---
    let bootstrap_fn = sched
        .atom_table()
        .intern("bootstrap")
        .expect("intern bootstrap");
    let _bootstrap = sched.spawn(
        module_v1.clone(),
        EntryPoint {
            function: bootstrap_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let worker = run_until_registered_process_parked(&mut sched, "purge_live_frame_worker");

    // --- Reload: load a fresh v2 Arc (distinct object) -> the registry demotes
    //         v1 to `old`. The parked worker's frames now point into the OLD
    //         instance. The v2 module is lowered against the live scheduler atom
    //         table so its atoms resolve in the same table. ---
    let (module_v2, repr_v2) = {
        let bytes = dreamvm_test_fixtures::fixture_bytes("purge_live_frame");
        let repr = dreamvm_loader::parse_beam(bytes).expect("parse v2");
        let m =
            lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower v2");
        (m, Arc::new(repr))
    };
    {
        let mut cs = sched.code_server();
        let result = cs.load_module(Arc::new(module_v2), repr_v2);
        assert_eq!(
            result,
            dreamvm_code_server::LoadResult::Upgraded,
            "second load must demote v1 to the old generation"
        );
        assert!(
            cs.entry(mod_name.atom()).unwrap().old.is_some(),
            "old generation must be present after the reload"
        );
        // The old generation must be the v1 Arc the worker's frames hold.
        assert!(
            Arc::ptr_eq(
                cs.entry(mod_name.atom()).unwrap().old.as_ref().unwrap(),
                &arc_v1
            ),
            "the old generation must be the exact v1 Arc the worker parked in"
        );
    }

    // --- THE PROOF: soft_purge must REFUSE (`false`) while the worker holds a
    //         live frame in the old instance. ---
    let verdict_refuse = run_soft_purge_driver(&mut sched, &module_v1, mod_atom.clone());
    assert_eq!(
        atom_str(&verdict_refuse).as_deref(),
        Some("false"),
        "soft_purge MUST return false while a parked process holds a live old \
         frame (OTP 29.0.1 contract; the Phoenix-rolling-reload correctness fix)"
    );
    // The old generation must be RETAINED on a refused soft_purge.
    assert!(
        sched
            .code_server()
            .entry(mod_name.atom())
            .unwrap()
            .old
            .is_some(),
        "old generation must be retained when soft_purge refuses"
    );

    // --- Release the worker so it returns out of the old frames and exits. ---
    {
        let stop = sched.atom_table().intern("stop").expect("intern stop");
        let stop_term = Term::atom_indexed(stop);
        let pt = sched.process_table_mut();
        assert!(pt.send(&worker, stop_term), "worker must still be alive");
    }
    sched.wake_for_signal(worker.clone());
    // Drive until the worker has exited (no longer in the table).
    for _ in 0..2_000 {
        if sched.process_table().get(&worker).is_none() {
            break;
        }
        if let RunResult::NodeTerminated(r) = sched.run_one() {
            panic!("node terminated draining worker: {r:?}");
        }
    }
    assert!(
        sched.process_table().get(&worker).is_none(),
        "worker must have exited after `stop`"
    );

    // --- soft_purge must now SUCCEED (`true`): no process holds an old frame. ---
    let verdict_ok = run_soft_purge_driver(&mut sched, &module_v1, mod_atom);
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
            .old
            .is_none(),
        "old generation must be dropped after a successful soft_purge"
    );
}

/// R1: `erlang:check_process_code(Pid, Module)` must DETECT a process holding a
/// live frame in the OLD instance of `Module` (the relup `load`/`purge`
/// pre-flight surface). Before R1 the BIF returned `false` unconditionally (a
/// stale pre-O4d stub) -- a silent BEAM-compat divergence.
///
/// OTP 29.0.1 contract (`beam_bif_load.c::erts_check_process_code`):
/// - a process WITH a live old-instance frame -> `true`
/// - once it returns out of the old frames and exits -> `false`
/// - the calling process itself (no old frame) -> `false`
#[test]
fn check_process_code_detects_a_process_holding_a_live_old_frame() {
    let (mut sched, module_v1, mod_name, worker) = stage_two_version_with_parked_old_worker();
    let mod_atom = Term::atom_indexed(mod_name.clone());
    let before_scan = sched
        .process_table()
        .get(&worker)
        .expect("parked worker remains live")
        .reductions;

    // THE PROOF: the parked worker holds a v1 (= entry.old) frame -> true.
    let verdict_old =
        run_check_process_code_driver(&mut sched, &module_v1, &worker, mod_atom.clone());
    assert_eq!(
        atom_str(&verdict_old).as_deref(),
        Some("true"),
        "check_process_code MUST return true while the target holds a live frame \
         in the OLD instance (OTP 29.0.1; the relup pre-flight contract)"
    );
    let after_scan = sched
        .process_table()
        .get(&worker)
        .expect("scan does not wake or terminate the parked worker")
        .reductions;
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
    let verdict_dead = run_check_process_code_driver(&mut sched, &module_v1, &worker, mod_atom);
    assert_eq!(
        atom_str(&verdict_dead).as_deref(),
        Some("false"),
        "check_process_code MUST return false for a dead/unknown target (OTP !rp)"
    );
}

/// R1: `code:purge(Module)` must KILL the processes still running old code and
/// drop the old generation, returning `true` iff a process was killed.
///
/// OTP 29.0.1 contract (`code.erl::purge/1`): "Returns true if successful and
/// any process is needed to be killed, otherwise false." The brutal purge is
/// the relup `remove` / `purge` instruction's teeth -- distinct from
/// `soft_purge`, which refuses rather than kills.
#[test]
fn purge_kills_the_process_running_old_code_and_drops_the_old_generation() {
    let (mut sched, module_v1, mod_name, worker) = stage_two_version_with_parked_old_worker();
    let mod_atom = Term::atom_indexed(mod_name.clone());

    // The parked worker holds a live old-instance frame, so purge must KILL it
    // and return `true`.
    let verdict = run_purge_driver(&mut sched, &module_v1, mod_atom);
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
            .old
            .is_none(),
        "old generation must be dropped after code:purge/1"
    );

    // The killed worker must no longer be alive: drive a few slots to let the
    // queued kill signal deliver, then assert it is gone.
    for _ in 0..2_000 {
        if sched.process_table().get(&worker).is_none() {
            break;
        }
        if let RunResult::NodeTerminated(r) = sched.run_one() {
            panic!("node terminated draining killed worker: {r:?}");
        }
    }
    assert!(
        sched.process_table().get(&worker).is_none(),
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
        sched
            .process_table_mut()
            .send(&self_purger, Term::atom_indexed(purge)),
        "the old-generation self-purger must still be alive"
    );
    sched.wake_for_signal(self_purger.clone());

    for _ in 0..5_000 {
        if sched.process_table().get(&self_purger).is_none() {
            break;
        }
        if let RunResult::NodeTerminated(reason) = sched.run_one() {
            panic!("node terminated while self-purger drained its kill: {reason:?}");
        }
    }

    assert!(
        sched.process_table().get(&self_purger).is_none(),
        "a caller running the exact old generation must not survive hard purge"
    );
    assert!(
        sched
            .code_server()
            .entry(mod_name.atom())
            .expect("module entry")
            .old
            .is_none(),
        "hard purge must still remove the old generation after killing its caller"
    );
}
