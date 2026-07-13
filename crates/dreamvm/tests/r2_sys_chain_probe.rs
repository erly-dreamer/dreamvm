//! R2 sys-chain fidelity probe: the relup suspend -> change_code -> resume
//! cycle works on DREAM exactly as on C BEAM, over a real OTP gen_server,
//! gen_statem, and supervisor running on DREAM's interpreter.
//!
//! ## What this proves (release-handling design doc §4 R2, the highest-risk chunk)
//!
//! `release_handler_1:eval/2` drives a relup's per-process upgrade as
//!   `sys:suspend(Pid)` -> `sys:change_code(Pid, Mod, OldVsn, Extra)` ->
//!   `sys:resume(Pid)`, and `release_handler_1:get_proc_state/1`
//! pattern-matches `sys:get_status(Pid)` as EXACTLY
//!   `{status, _, {module, _}, [_, State, _, _, _]}`
//! with `State :: running | suspended`
//! (`lib/sasl/src/release_handler_1.erl:661-671`, pinned OTP 29.0.1).
//!
//! A one-element-off status list, or a wrong SysState atom, fails the relup
//! past `point_of_no_return` and leaves a node half-upgraded -- the §5.1
//! "highest risk" failure mode. So this probe asserts, on DREAM:
//!
//! 1. `sys:get_status/1` returns the exact 5-element status shape with
//!    `SysState = running` while the process runs;
//! 2. `sys:suspend/1` flips the SysState to `suspended` (same shape);
//! 3. `sys:change_code/4` while suspended dispatches the behaviour's
//!    code_change with the right ARITY and the right `(OldVsn, Extra)` args --
//!    gen_server `code_change/3`, gen_statem `code_change/4`,
//!    supervisor `code_change/3` (re-runs init/1, diffs child specs);
//! 4. `sys:resume/1` restores `SysState = running`;
//! 5. the code_change callback's recorded `{OldVsn, Extra}` is observable via
//!    `sys:get_state/1` (so the callback provably FIRED, not no-op'd).
//!
//! DREAM runs OTP's own `sys.beam` / `gen.beam` / `gen_server.beam` /
//! `gen_statem.beam` / `supervisor.beam` -- it provides NO sys-chain code. The
//! whole protocol rides DREAM's substrate: the `{system, From, Msg}` message
//! round-trip (`gen:call` monitor + selective receive + `gen:reply`), the
//! process dictionary (`get/0` for the PDict element of the status reply),
//! `erlang:function_exported/3` (the format_status / system_get_state probes
//! in `sys:get_status`/`do_get_state`), and the behaviour loops themselves.
//! This probe is the conformance proof that those substrate pieces carry the
//! sys-chain faithfully.
//!
//! ## Differential oracle (ADR 0008)
//!
//! The identical driver (`r2_sys_chain_driver:run/0`) was run on the pinned
//! C BEAM (OTP 29.0.1) and returns `{pass, [...]}` with each leg's
//! `sys:get_status/1` reply in the exact 5-element shape this probe asserts.
//! The driver crashes with a `badmatch` (-> abnormal exit captured here) on
//! any shape / state / callback-arg divergence. DREAM matching `{pass, ...}`
//! is the differential pass.
//!
//! ## Skips cleanly when OTP 29.0.1 is not installed
//!
//! `mise install` provisions the pinned toolchain; CI has it. A local agent
//! without it gets a skip notice instead of a failure.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule};
use dreamvm_process::ExitReason;
use dreamvm_sched::{BEAM_INTERP_STACK_SIZE, EntryPoint, RunResult, Scheduler, SpawnOpts};
use dreamvm_term::{OffHeapTerm, ReprView, Term};

// ---------------------------------------------------------------------------
// Helpers (same shape as gen_event_probe.rs)
// ---------------------------------------------------------------------------

fn mise_otp_root() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let root = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1");
    root.is_dir().then_some(root)
}

fn collect_otp_ebin_dirs(otp_root: &Path) -> Vec<PathBuf> {
    let lib_dir = otp_root.join("lib");
    let Ok(read) = std::fs::read_dir(&lib_dir) else {
        return Vec::new();
    };
    let mut ebins: Vec<PathBuf> = read
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();
    ebins.sort();
    ebins
}

/// Load a module from raw bytes and register it with the scheduler.
fn preload_bytes(sched: &mut Scheduler, label: &str, bytes: &[u8]) -> DreamModule {
    struct L<'a>(&'a AtomTable);
    impl AtomLowerer for L<'_> {
        fn lower_atom(&self, a: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
            self.0.intern(a.as_str()).expect("atom table cap")
        }
    }
    let repr = dreamvm_loader::parse_beam(bytes)
        .unwrap_or_else(|e| panic!("{label}.beam: parse failed: {e:?}"));
    let module: DreamModule = dreamvm_ir::lower(&repr, &L(sched.atom_table()), &BifTable::new())
        .unwrap_or_else(|e| panic!("{label}.beam: lower failed: {e:?}"));
    sched.register_module(Arc::new(module.clone()));
    module
}

/// Drive the scheduler until `entry` exits. The sys-chain round-trips
/// (gen:call monitor + selective receive on each get_status / suspend /
/// change_code / resume) park processes in receive-wait, so tolerate transient
/// `Drained` until a long consecutive run signals a true deadlock.
fn drive_to_exit(sched: &mut Scheduler, entry: &erly_symbols::Pid) -> Result<Term, String> {
    let mut consecutive_drains = 0;
    for _ in 0..2_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if &pid == entry => {
                return Ok(value);
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("driver exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("driver raised: {exc:?}"));
            }
            RunResult::Drained => {
                consecutive_drains += 1;
                if consecutive_drains > 50 {
                    return Err("scheduler drained repeatedly: sys-chain round-trip \
                                deadlocked (a behaviour process never answered a \
                                {system, From, Msg} request)"
                        .into());
                }
            }
            _ => consecutive_drains = 0,
        }
    }
    Err("driver did not reach a terminal state in 2000000 slots".into())
}

/// Assert `term` is the exact 5-element sys status shape
/// `{status, Pid, {module, Mod}, [PDict, SysState, Parent, Dbg, Misc]}` and
/// that `SysState` matches `expect_state`. Returns the SysState atom name.
fn assert_status_shape(term: &Term, leg: &str, expect_state: &str) {
    let ReprView::Tuple(top) = term.view() else {
        panic!("{leg}: sys:get_status reply must be a tuple; got {term:?}");
    };
    assert_eq!(
        top.len(),
        4,
        "{leg}: sys:get_status reply must be a 4-tuple \
         {{status, Pid, {{module, Mod}}, FieldList}}; got arity {} ({term:?})",
        top.len()
    );
    // element 0: the atom `status`
    match top[0].view() {
        ReprView::Atom(a) if a.atom().as_str() == "status" => {}
        other => panic!("{leg}: status tuple tag must be `status`; got {other:?}"),
    }
    // element 1: the subject pid
    assert!(
        matches!(top[1].view(), ReprView::Pid(_)),
        "{leg}: status element 2 must be the subject Pid; got {:?}",
        top[1]
    );
    // element 2: `{module, Mod}`
    match top[2].view() {
        ReprView::Tuple(m) if m.len() == 2 => match m[0].view() {
            ReprView::Atom(a) if a.atom().as_str() == "module" => {}
            other => panic!("{leg}: status element 3 must be {{module, Mod}}; got tag {other:?}"),
        },
        other => panic!("{leg}: status element 3 must be {{module, Mod}}; got {other:?}"),
    }
    // element 3: the field list [PDict, SysState, Parent, Dbg, Misc] -- EXACTLY 5
    let fields = collect_list(&top[3])
        .unwrap_or_else(|| panic!("{leg}: status element 4 must be a proper list"));
    assert_eq!(
        fields.len(),
        5,
        "{leg}: sys:get_status field list must have EXACTLY 5 elements \
         [PDict, SysState, Parent, Dbg, Misc] (release_handler_1 pattern-matches \
         this arity); got {} elements: {:?}",
        fields.len(),
        fields
    );
    // field[1]: SysState :: running | suspended
    match fields[1].view() {
        ReprView::Atom(a) => {
            let s = a.atom().as_str();
            assert!(
                s == "running" || s == "suspended",
                "{leg}: SysState must be running|suspended; got `{s}`"
            );
            assert_eq!(
                s, expect_state,
                "{leg}: expected SysState `{expect_state}`; got `{s}`"
            );
        }
        other => panic!("{leg}: SysState must be an atom; got {other:?}"),
    }
}

/// Collect a proper Erlang list into a Vec, or None if improper.
fn collect_list(term: &Term) -> Option<Vec<Term>> {
    let mut out = Vec::new();
    let mut cur = term.clone();
    loop {
        match cur.view() {
            ReprView::Nil => return Some(out),
            ReprView::Cons(head, tail) => {
                out.push(head.clone());
                cur = tail.clone();
            }
            _ => return None,
        }
    }
}

// ---------------------------------------------------------------------------
// Probe
// ---------------------------------------------------------------------------

/// R2 sys-chain fidelity: suspend -> get_status(suspended) -> change_code ->
/// resume -> get_status(running) over a real gen_server, gen_statem, and
/// supervisor on DREAM, asserting the exact `sys:get_status/1` shape that
/// `release_handler_1` pattern-matches and the right code_change routing.
#[test]
fn r2_sys_chain_suspend_change_code_resume() {
    let Some(otp_root) = mise_otp_root() else {
        eprintln!(
            "skipping r2_sys_chain_probe: mise OTP 29.0.1 not installed. \
             Run `mise install` to provision the pinned toolchain."
        );
        return;
    };

    let otp_ebins = collect_otp_ebin_dirs(&otp_root);
    assert!(
        !otp_ebins.is_empty(),
        "expected ebin dirs under {}/lib",
        otp_root.display()
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    for ebin in &otp_ebins {
        sched.code_path_mut().add_pathz(ebin.clone());
    }
    // Seed the logger ETS table so `logger_config:get(Tid, _)` succeeds without
    // a live `logger_server`. The gen_statem and supervisor sys-message paths
    // emit log events through `logger:log_allowed/4` -> `logger_config:get/2`
    // (`ets:lookup`); without the seeded table that lookup raises `badarg`.
    // This is the same seeding `Vm::run_scheduled` performs for the gen_server /
    // gen_statem lifecycle tests in `crates/dreamvm/src/lib.rs`.
    sched.init_otp_logger_ets();

    // Preload the four R2 fixtures: the driver + the three behaviour modules.
    // (gen / proc_lib / sys / gen_server / gen_statem / supervisor autoload
    // from the OTP code path.)
    let driver_mod = preload_bytes(
        &mut sched,
        "r2_sys_chain_driver",
        dreamvm_test_fixtures::fixture_bytes("r2_sys_chain_driver"),
    );
    preload_bytes(
        &mut sched,
        "r2_sys_gen_server",
        dreamvm_test_fixtures::fixture_bytes("r2_sys_gen_server"),
    );
    preload_bytes(
        &mut sched,
        "r2_sys_gen_statem",
        dreamvm_test_fixtures::fixture_bytes("r2_sys_gen_statem"),
    );
    preload_bytes(
        &mut sched,
        "r2_sys_supervisor",
        dreamvm_test_fixtures::fixture_bytes("r2_sys_supervisor"),
    );

    let run_fn = sched.atom_table().intern("run").expect("intern run");

    // The sys-chain involves selective receives (every gen:call) which needs
    // the full interp stack, so spawn + drive on a large-stack thread.
    let result: Result<OffHeapTerm, String> = std::thread::scope(|s| {
        std::thread::Builder::new()
            .name("r2-sys-chain-probe".into())
            .stack_size(BEAM_INTERP_STACK_SIZE)
            .spawn_scoped(s, || {
                let entry = sched.spawn(
                    driver_mod,
                    EntryPoint {
                        function: run_fn,
                        args: vec![],
                    },
                    SpawnOpts::default(),
                );
                drive_to_exit(&mut sched, &entry).map(|term| OffHeapTerm::detach(&term))
            })
            .expect("spawn r2-sys-chain probe thread")
            .join()
            .expect("r2-sys-chain probe thread panicked")
    });

    let value = result
        .unwrap_or_else(|e| {
            panic!(
                "r2_sys_chain_probe: the driver did not return cleanly.\n\
             The driver crashes with a badmatch on ANY sys-chain divergence: a \
             wrong sys:get_status shape, a SysState not flipping to suspended/back \
             to running, a code_change callback that did not fire with the right \
             (OldVsn, Extra), or a behaviour-routing mistake (code_change/3 vs /4).\n\
             First failure:\n  {e}\n\n\
             Hint: DREAMVM_TRACE_DISPATCH=1 for a dispatch trace."
            )
        })
        .into_term();

    // The driver returns {pass, [{gen_server, GSStatus}, {gen_statem, STStatus},
    // {supervisor, SVStatus}]}. Re-assert the top-level pass tag here so a
    // future driver change that silently drops a leg is caught.
    let ReprView::Tuple(top) = value.view() else {
        panic!("driver must return a {{pass, Legs}} tuple; got {value:?}");
    };
    assert_eq!(
        top.len(),
        2,
        "driver result must be a 2-tuple; got {value:?}"
    );
    match top[0].view() {
        ReprView::Atom(a) if a.atom().as_str() == "pass" => {}
        other => panic!(
            "driver result tag must be `pass` (any sys-chain divergence crashes \
             the driver instead); got {other:?}"
        ),
    }

    // Walk the legs and re-assert the RUNNING-state status shape captured by
    // each behaviour, so the Rust side independently verifies the exact
    // 5-element `sys:get_status` field list (not just the driver's matches).
    let legs = collect_list(&top[1]).expect("driver result legs must be a proper list");
    assert_eq!(
        legs.len(),
        3,
        "driver must report all three behaviour legs (gen_server, gen_statem, \
         supervisor); got {} legs",
        legs.len()
    );
    let mut seen = Vec::new();
    for leg in &legs {
        let ReprView::Tuple(pair) = leg.view() else {
            panic!("each leg must be a {{Behaviour, Status}} pair; got {leg:?}");
        };
        assert_eq!(pair.len(), 2, "leg pair must be a 2-tuple; got {leg:?}");
        let name = match pair[0].view() {
            ReprView::Atom(a) => a.atom().as_str().to_owned(),
            other => panic!("leg behaviour tag must be an atom; got {other:?}"),
        };
        // Each captured status was taken while the process was RUNNING.
        assert_status_shape(&pair[1], &name, "running");
        seen.push(name);
    }
    seen.sort();
    assert_eq!(
        seen,
        vec![
            "gen_server".to_owned(),
            "gen_statem".to_owned(),
            "supervisor".to_owned()
        ],
        "driver must cover gen_server + gen_statem + supervisor; covered {seen:?}"
    );
}
