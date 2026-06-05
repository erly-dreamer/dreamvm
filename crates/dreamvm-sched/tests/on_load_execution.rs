//! v0.6 G1: on_load hook actual execution.
//!
//! Tests that modules with `-on_load(F/0)` have their hook function executed
//! before the module becomes visible to other processes.
//!
//! OTP semantics (code_server.erl:schedule_on_load, beam_bif_load.c):
//! - A module with an on_load attribute is staged in the code server but is
//!   NOT visible (callable) until the on_load function runs and returns `ok`.
//! - The on_load function runs in a separate spawned process.
//! - `ok` return -> module committed, becomes callable.
//! - Non-`ok` return -> module rolled back (stays undef or reverts to prior
//!   generation).
//!
//! Test matrix:
//! 1. `on_load_ok`: hook writes `persistent_term:put(on_load_ok_key, on_load_ran)`,
//!    returns `ok`. After load, `persistent_term:get/1` returns `on_load_ran`
//!    and the module is in the dispatch table.
//! 2. `on_load_fail`: hook returns `{error, init_failed}`. The module load is
//!    rolled back; it is absent from the dispatch table and the code server.
//! 3. Auto-load of an on_load module: a cross-module call triggers auto-load;
//!    on_load runs before the call resolves; the caller gets the result.
//!
//! Fixtures: `dreamvm-test-fixtures/sources/on_load_ok.erl` and
//! `on_load_fail.erl`, compiled against OTP 29.0.1 and committed.
//!
//! OTP reference: code_server.erl:1386-1398 (schedule_on_load),
//! 1400-1403 (on_load_down), 1360-1368 (handle_loader finish_on_load).

use std::path::PathBuf;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_persistent_term::{diag_get, reset_for_test};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{Repr, Term};

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Build a BIF table that includes `erlang:*` and `persistent_term:*`.
///
/// `BifTable::new()` only covers `erlang:*`. On-load functions that call
/// `persistent_term:put/2` need the extended table. This mirrors the
/// production `build_bif_table()` in the `dreamvm` top-level crate, but is
/// defined here to avoid a dev-dep cycle (dreamvm-sched -> dreamvm).
fn bif_table_with_persistent_term() -> BifTable {
    let mut table = BifTable::new();
    table.extend(
        dreamvm_persistent_term::BIF_REGISTRY
            .iter()
            .map(|e| (e.module, e.function, e.arity, e.cost, e.func)),
    );
    table
}

/// Drive the scheduler until `entry_pid` exits, returning the exit value.
fn drive_to_exit(sched: &mut Scheduler, entry_pid: &erly_symbols::Pid) -> Term {
    for _ in 0..10_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if &pid == entry_pid => return value,
            RunResult::Exception(pid, err) if &pid == entry_pid => {
                panic!("entry pid raised: {err:?}")
            }
            RunResult::Drained => panic!("scheduler drained before entry pid exited"),
            RunResult::NodeTerminated(r) => panic!("node terminated: {r:?}"),
            _ => {}
        }
    }
    panic!("entry pid did not exit within 10_000 slots")
}

/// Locate the mise-pinned erlc.
fn erlc_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let erlc =
        std::path::Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1/bin/erlc");
    erlc.is_file().then_some(erlc)
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-on-load-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir");
    p
}

/// Build a scheduler with `dir` on the code path and a BIF table that includes
/// `erlang:*` + `persistent_term:*`. on_load fixtures use `persistent_term:put/2`
/// so the extended table is required.
fn sched_with_code_path(dir: &std::path::Path) -> Scheduler {
    let mut sched = Scheduler::new(AtomTable::default(), bif_table_with_persistent_term());
    sched.code_path_mut().add_pathz(dir.to_path_buf());
    sched
}

/// --- Test 1: on_load_ok -------------------------------------------------------
///
/// `on_load_ok` module has `-on_load(init/0)`. `init/0` writes to
/// `persistent_term` and returns `ok`.
///
/// After `ensure_module_loaded`:
/// - Module is in the dispatch table (callable).
/// - `persistent_term:get(on_load_ok_key)` returns `on_load_ran`.
///
/// This is the decisive proof that the on_load hook ran before the module
/// became visible.
#[test]
fn on_load_ok_hook_runs_and_module_is_visible() {
    // Reset persistent_term between tests (process-global state).
    reset_for_test();

    let dir = unique_tmpdir("on_load_ok");

    // Place the committed fixture on the code path.
    let bytes = dreamvm_test_fixtures::fixture_bytes("on_load_ok");
    std::fs::write(dir.join("on_load_ok.beam"), bytes).expect("write on_load_ok.beam");

    let mut sched = sched_with_code_path(&dir);
    let module_idx = sched.atom_table().intern("on_load_ok").expect("intern");

    // Before loading: module must not be in the dispatch table.
    assert!(
        !sched.module_table().contains_key(&module_idx),
        "module must not be in dispatch table before ensure_module_loaded"
    );

    // Load the module. ensure_module_loaded detects the on_load instruction,
    // spawns the on_load runner (Module:init/0), drives it, and commits the
    // load only after it returns `ok`.
    let result = sched.ensure_module_loaded(&module_idx);
    assert!(
        result.is_ok(),
        "ensure_module_loaded must succeed for on_load_ok: {result:?}"
    );
    assert!(result.unwrap(), "must report loaded=true");

    // After loading: module is in the dispatch table.
    assert!(
        sched.module_table().contains_key(&module_idx),
        "module must be in dispatch table after successful on_load"
    );

    // The on_load side effect: persistent_term:put(on_load_ok_key, on_load_ran).
    let key = Term::atom(erly_symbols::Atom::from_utf8(b"on_load_ok_key").expect("atom"));
    let stored = diag_get(&key);
    assert!(
        stored.is_some(),
        "persistent_term must contain on_load_ok_key after on_load ran"
    );
    let expected = Term::atom(erly_symbols::Atom::from_utf8(b"on_load_ran").expect("atom"));
    assert_eq!(
        stored.unwrap(),
        expected,
        "persistent_term value must be on_load_ran"
    );
}

/// --- Test 2: on_load_fail -----------------------------------------------------
///
/// `on_load_fail` module has `-on_load(init/0)`. `init/0` returns
/// `{error, init_failed}` (non-ok).
///
/// After `ensure_module_loaded`:
/// - ensure_module_loaded returns Err (on_load failed).
/// - Module is NOT in the dispatch table.
/// - Module is NOT in the code server as a current generation.
#[test]
fn on_load_fail_rolls_back_module() {
    reset_for_test();

    let dir = unique_tmpdir("on_load_fail");

    let bytes = dreamvm_test_fixtures::fixture_bytes("on_load_fail");
    std::fs::write(dir.join("on_load_fail.beam"), bytes).expect("write on_load_fail.beam");

    let mut sched = sched_with_code_path(&dir);
    let module_idx = sched.atom_table().intern("on_load_fail").expect("intern");
    let module_name_atom = erly_symbols::Atom::from_utf8(b"on_load_fail").expect("atom");

    // ensure_module_loaded must fail when on_load returns non-ok.
    let result = sched.ensure_module_loaded(&module_idx);
    assert!(
        result.is_err(),
        "ensure_module_loaded must fail when on_load returns non-ok"
    );

    // Module must not be in the dispatch table.
    assert!(
        !sched.module_table().contains_key(&module_idx),
        "module must not be in dispatch table after failed on_load"
    );

    // Module must not be in the code server as a current generation.
    assert!(
        !sched.code_server().is_loaded(&module_name_atom),
        "module must not be loaded in code server after failed on_load rollback"
    );
}

/// --- Test 3: auto-load triggers on_load on cross-module call ------------------
///
/// When a process calls into an unloaded module that has an on_load function,
/// the auto-load hook resolves the module, runs on_load, then resumes the
/// calling process at the original call site.
///
/// Uses a driver module compiled at test time (requires erlc).
///
/// OTP: this exercises the `error_handler:undefined_function/3` ->
/// `code:ensure_loaded/1` auto-load path, which in DREAM is implemented as
/// `InterpError::ModuleNotLoaded` -> `Scheduler::ensure_module_loaded`.
#[test]
fn auto_load_runs_on_load_before_resuming_caller() {
    let erlc = match erlc_path() {
        Some(p) => p,
        None => {
            eprintln!("skipped: mise erlc 29.0.1 not found");
            return;
        }
    };

    reset_for_test();

    let dir = unique_tmpdir("autoload_on_load");

    // Compile a driver: `on_load_driver:run(Mod) -> Mod:answer().`
    let driver_src = r#"-module(on_load_driver).
-export([run/1]).
run(Mod) -> Mod:answer().
"#;
    let driver_erl = dir.join("on_load_driver.erl");
    std::fs::write(&driver_erl, driver_src).expect("write driver .erl");
    let status = std::process::Command::new(&erlc)
        .arg("-o")
        .arg(&dir)
        .arg(&driver_erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for on_load_driver");

    // Place the committed on_load_ok fixture on the code path.
    let on_load_bytes = dreamvm_test_fixtures::fixture_bytes("on_load_ok");
    std::fs::write(dir.join("on_load_ok.beam"), on_load_bytes).expect("write on_load_ok.beam");

    let mut sched = sched_with_code_path(&dir);

    // Load and register only the driver module. on_load_ok is intentionally
    // NOT registered; it will be auto-loaded when the driver calls it.
    let driver_bytes = std::fs::read(dir.join("on_load_driver.beam")).expect("read driver beam");
    let driver_repr = dreamvm_loader::parse_beam(&driver_bytes).expect("parse driver");
    let driver_module: DreamModule = lower(
        &driver_repr,
        &TableLowerer(sched.atom_table()),
        &BifTable::new(),
    )
    .expect("lower driver");
    sched.register_module(Arc::new(driver_module.clone()));

    // Spawn `on_load_driver:run(on_load_ok)`.
    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let on_load_ok_atom = Term(Repr::Atom(
        sched
            .atom_table()
            .intern("on_load_ok")
            .expect("intern on_load_ok"),
    ));
    let entry_pid = sched.spawn(
        driver_module,
        EntryPoint {
            function: run_fn,
            args: vec![on_load_ok_atom],
        },
        SpawnOpts::default(),
    );

    // Drive to completion. The cross-module call to on_load_ok:answer()
    // triggers auto-load, which runs the on_load hook, then resumes the
    // driver process. on_load_ok:answer() returns 42.
    let result = drive_to_exit(&mut sched, &entry_pid);

    assert_eq!(
        result,
        Term(Repr::Int(42)),
        "auto-loaded on_load module must return correct answer/0 result"
    );

    // Verify the on_load side effect ran.
    let key = Term::atom(erly_symbols::Atom::from_utf8(b"on_load_ok_key").expect("atom"));
    let stored = diag_get(&key);
    assert!(
        stored.is_some(),
        "on_load side effect (persistent_term write) must be visible after auto-load"
    );
}
