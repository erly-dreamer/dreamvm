//! v0.6 G1: on_load hook actual execution.
//!
//! Chain S Phase 1: persistent_term is now per-VM, not process-global.
//! Tests use sched.persistent_term_table() instead of the global diag_get/reset_for_test.

use std::path::PathBuf;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{ReprView, Term};

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn bif_table_with_persistent_term() -> BifTable {
    let mut table = BifTable::new();
    table.extend(
        dreamvm_persistent_term::BIF_REGISTRY
            .iter()
            .map(|e| (e.module, e.function, e.arity, e.cost, e.func)),
    );
    table
}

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

fn sched_with_code_path(dir: &std::path::Path) -> Scheduler {
    let sched = Scheduler::new(AtomTable::default(), bif_table_with_persistent_term());
    sched.code_path_mut().add_pathz(dir.to_path_buf());
    sched
}

#[test]
fn on_load_ok_hook_runs_and_module_is_visible() {
    let dir = unique_tmpdir("on_load_ok");
    let bytes = dreamvm_test_fixtures::fixture_bytes("on_load_ok");
    std::fs::write(dir.join("on_load_ok.beam"), bytes).expect("write on_load_ok.beam");

    let mut sched = sched_with_code_path(&dir);
    let module_idx = sched.atom_table().intern("on_load_ok").expect("intern");

    assert!(
        !sched.module_table().contains_key(&module_idx),
        "module must not be in dispatch table before ensure_module_loaded"
    );

    let result = sched.ensure_module_loaded(&module_idx);
    assert!(
        result.is_ok(),
        "ensure_module_loaded must succeed: {result:?}"
    );
    assert!(result.unwrap(), "must report loaded=true");

    assert!(
        sched.module_table().contains_key(&module_idx),
        "module must be in dispatch table after successful on_load"
    );

    let key = Term::atom(erly_symbols::Atom::from_utf8(b"on_load_ok_key").expect("atom"));
    let stored = dreamvm_persistent_term::diag_get(&key, sched.persistent_term_table());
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

#[test]
fn on_load_fail_rolls_back_module() {
    let dir = unique_tmpdir("on_load_fail");
    let bytes = dreamvm_test_fixtures::fixture_bytes("on_load_fail");
    std::fs::write(dir.join("on_load_fail.beam"), bytes).expect("write on_load_fail.beam");

    let mut sched = sched_with_code_path(&dir);
    let module_idx = sched.atom_table().intern("on_load_fail").expect("intern");
    let module_name_atom = erly_symbols::Atom::from_utf8(b"on_load_fail").expect("atom");

    let result = sched.ensure_module_loaded(&module_idx);
    assert!(
        result.is_err(),
        "ensure_module_loaded must fail when on_load returns non-ok"
    );

    assert!(
        !sched.module_table().contains_key(&module_idx),
        "module must not be in dispatch table after failed on_load"
    );

    assert!(
        !sched.code_server().is_loaded(&module_name_atom),
        "module must not be loaded in code server after failed on_load rollback"
    );
}

#[test]
fn auto_load_runs_on_load_before_resuming_caller() {
    let erlc = match erlc_path() {
        Some(p) => p,
        None => {
            eprintln!("skipped: mise erlc 29.0.1 not found");
            return;
        }
    };

    let dir = unique_tmpdir("autoload_on_load");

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

    let on_load_bytes = dreamvm_test_fixtures::fixture_bytes("on_load_ok");
    std::fs::write(dir.join("on_load_ok.beam"), on_load_bytes).expect("write on_load_ok.beam");

    let mut sched = sched_with_code_path(&dir);

    let driver_bytes = std::fs::read(dir.join("on_load_driver.beam")).expect("read driver beam");
    let driver_repr = dreamvm_loader::parse_beam(&driver_bytes).expect("parse driver");
    let driver_module: DreamModule = lower(
        &driver_repr,
        &TableLowerer(sched.atom_table()),
        &BifTable::new(),
    )
    .expect("lower driver");
    sched.register_module(Arc::new(driver_module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let on_load_ok_atom = Term::atom_indexed(
        sched
            .atom_table()
            .intern("on_load_ok")
            .expect("intern on_load_ok"),
    );
    let entry_pid = sched.spawn(
        driver_module,
        EntryPoint {
            function: run_fn,
            args: vec![on_load_ok_atom],
        },
        SpawnOpts::default(),
    );

    let result = drive_to_exit(&mut sched, &entry_pid);

    assert_eq!(
        result,
        Term::int(42),
        "auto-loaded on_load module must return 42"
    );

    let key = Term::atom(erly_symbols::Atom::from_utf8(b"on_load_ok_key").expect("atom"));
    let stored = dreamvm_persistent_term::diag_get(&key, sched.persistent_term_table());
    assert!(
        stored.is_some(),
        "on_load side effect must be visible after auto-load"
    );
}

fn native_answer(_args: &[Term]) -> NativeOutcome {
    NativeOutcome::Return(Term::int(42))
}

/// Runtime intercepts are emulator services, not native-backed wrapper calls.
/// A resolvable `code.beam` must not make `code:ensure_loaded/1` autoload that
/// wrapper before DREAM's code-loading intercept has a chance to run.
#[test]
fn runtime_intercept_precedes_unrelated_wrapper_autoload() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipped: mise erlc 29.0.1 not found");
        return;
    };

    let dir = unique_tmpdir("intercept_before_wrapper");
    let sources = [
        (
            "code",
            "-module(code).\n-export([marker/0]).\nmarker() -> wrapper_ran.\n",
        ),
        (
            "intercept_target",
            "-module(intercept_target).\n-export([answer/0]).\nanswer() -> 42.\n",
        ),
        (
            "intercept_driver",
            "-module(intercept_driver).\n-export([run/0]).\n\
             run() -> code:ensure_loaded(intercept_target).\n",
        ),
    ];
    for (name, source) in sources {
        let path = dir.join(format!("{name}.erl"));
        std::fs::write(&path, source).expect("write fixture source");
        let status = std::process::Command::new(&erlc)
            .arg("-o")
            .arg(&dir)
            .arg(&path)
            .status()
            .expect("spawn erlc");
        assert!(status.success(), "erlc failed for {name}");
    }

    let mut sched = sched_with_code_path(&dir);
    let driver_bytes = std::fs::read(dir.join("intercept_driver.beam")).expect("read driver");
    let driver_repr = dreamvm_loader::parse_beam(&driver_bytes).expect("parse driver");
    let driver_module: DreamModule = lower(
        &driver_repr,
        &TableLowerer(sched.atom_table()),
        &BifTable::new(),
    )
    .expect("lower driver");
    sched.register_module(Arc::new(driver_module.clone()));

    let run = sched.atom_table().intern("run").expect("intern run");
    let entry_pid = sched.spawn(
        driver_module,
        EntryPoint {
            function: run,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let result = drive_to_exit(&mut sched, &entry_pid);

    let ReprView::Tuple(parts) = result.view() else {
        panic!("code:ensure_loaded/1 must return {{module, Module}}, got {result:?}");
    };
    assert_eq!(parts.len(), 2);
    assert_eq!(
        parts[0].as_atom().map(|a| a.atom().as_str()),
        Some("module")
    );
    assert_eq!(
        parts[1].as_atom().map(|a| a.atom().as_str()),
        Some("intercept_target")
    );
    assert!(
        sched
            .code_server()
            .is_loaded(&erly_symbols::Atom::from_utf8(b"intercept_target").unwrap()),
        "the runtime intercept must load the requested module"
    );
    assert!(
        !sched
            .code_server()
            .is_loaded(&erly_symbols::Atom::from_utf8(b"code").unwrap()),
        "the unrelated wrapper must not load before the runtime intercept"
    );
}

/// A native-backed export must not make its BEAM wrapper optional. The wrapper
/// owns the module load transaction and its `on_load` side effects; the native
/// implementation becomes callable only after that transaction commits.
#[test]
fn native_backed_call_loads_wrapper_and_runs_on_load_first() {
    let erlc = match erlc_path() {
        Some(path) => path,
        None => {
            eprintln!("skipped: mise erlc 29.0.1 not found");
            return;
        }
    };

    let dir = unique_tmpdir("native_backed_on_load");
    let wrapper_src = r#"-module(native_on_load).
-export([answer/0, init/0]).
-on_load(init/0).
init() -> persistent_term:put(native_on_load_key, on_load_ran), ok.
answer() -> erlang:nif_error(nif_not_loaded).
"#;
    let driver_src = r#"-module(native_on_load_driver).
-export([run/0]).
run() -> native_on_load:answer().
"#;
    let wrapper_erl = dir.join("native_on_load.erl");
    let driver_erl = dir.join("native_on_load_driver.erl");
    std::fs::write(&wrapper_erl, wrapper_src).expect("write wrapper .erl");
    std::fs::write(&driver_erl, driver_src).expect("write driver .erl");
    let status = std::process::Command::new(&erlc)
        .arg("-o")
        .arg(&dir)
        .arg(&wrapper_erl)
        .arg(&driver_erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for native on_load fixture");

    let mut bif_table = bif_table_with_persistent_term();
    bif_table.extend([(
        "native_on_load",
        "answer",
        0,
        1,
        native_answer as dreamvm_error::BifFn,
    )]);
    let mut sched = Scheduler::new(AtomTable::default(), bif_table.clone());
    sched.code_path_mut().add_pathz(dir.clone());

    let driver_bytes =
        std::fs::read(dir.join("native_on_load_driver.beam")).expect("read driver beam");
    let driver_repr = dreamvm_loader::parse_beam(&driver_bytes).expect("parse driver");
    let driver_module: DreamModule =
        lower(&driver_repr, &TableLowerer(sched.atom_table()), &bif_table).expect("lower driver");
    sched.register_module(Arc::new(driver_module.clone()));

    let run = sched.atom_table().intern("run").expect("intern run");
    let entry_pid = sched.spawn(
        driver_module,
        EntryPoint {
            function: run,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    assert_eq!(drive_to_exit(&mut sched, &entry_pid), Term::int(42));

    let key = Term::atom(erly_symbols::Atom::from_utf8(b"native_on_load_key").expect("atom"));
    let stored = dreamvm_persistent_term::diag_get(&key, sched.persistent_term_table());
    assert_eq!(
        stored,
        Some(Term::atom(
            erly_symbols::Atom::from_utf8(b"on_load_ran").expect("atom")
        )),
        "the wrapper's on_load side effect must happen before native dispatch"
    );
}

// ---------------------------------------------------------------------------
// B1: prim_file + prim_buffer on_load short-circuit
//
// DREAM's BIF table natively provides the entire prim_file:* and prim_buffer:*
// surface. These modules' on_load bodies (when present) call erlang:load_nif/2
// to install C NIFs -- a call DREAM does not support. Without the short-circuit,
// the on_load process would crash on the `ok = load_nif(...)` badmatch, rolling
// back the module and making it undef.
//
// The tests below compile synthetic prim_file / prim_buffer modules whose
// on_load returns `not_ok` (simulating the load_nif failure). Without the
// short-circuit the module would be rolled back; with it, the module is
// committed regardless of what the on_load body returns.
//
// Note: OTP 29's real prim_file.beam and prim_buffer.beam do NOT declare
// `-on_load`, so on_load_function() returns None for them and
// run_on_load_for_module is never called. The guard is exercised here via
// synthetic modules named `prim_file` / `prim_buffer` to cover older OTP
// versions and any downstream BEAM compilers that may add `-on_load`.
// ---------------------------------------------------------------------------

#[test]
fn prim_file_on_load_short_circuit_even_when_body_returns_non_ok() {
    // Compile a synthetic prim_file.beam whose on_load body returns `not_ok`.
    // Without the B1 guard this would roll back the module (on_load returned
    // non-ok); with the guard the module must be committed and visible.
    let erlc = match erlc_path() {
        Some(p) => p,
        None => {
            eprintln!("skipped: mise erlc 29.0.1 not found");
            return;
        }
    };

    let dir = unique_tmpdir("b1_prim_file");

    let src = r#"-module(prim_file).
-export([on_load/0]).
-on_load(on_load/0).
on_load() -> not_ok.
"#;
    let erl = dir.join("prim_file.erl");
    std::fs::write(&erl, src).expect("write prim_file.erl");
    let status = std::process::Command::new(&erlc)
        .arg("-o")
        .arg(&dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for synthetic prim_file");

    let mut sched = sched_with_code_path(&dir);
    let module_idx = sched.atom_table().intern("prim_file").expect("intern");

    let result = sched.ensure_module_loaded(&module_idx);

    // The short-circuit fires: on_load body is skipped entirely, module is
    // committed regardless of what the body would have returned.
    assert!(
        result.is_ok(),
        "ensure_module_loaded(prim_file) must succeed with B1 short-circuit: {result:?}"
    );
    assert!(result.unwrap(), "must report loaded=true");
    assert!(
        sched.module_table().contains_key(&module_idx),
        "prim_file must be visible after load -- B1 short-circuit must have fired"
    );
}

#[test]
fn prim_buffer_on_load_short_circuit_even_when_body_returns_non_ok() {
    // Compile a synthetic prim_buffer.beam whose on_load body returns `not_ok`.
    // Without the B1 guard this would roll back the module; with it, the module
    // must be committed and visible.
    let erlc = match erlc_path() {
        Some(p) => p,
        None => {
            eprintln!("skipped: mise erlc 29.0.1 not found");
            return;
        }
    };

    let dir = unique_tmpdir("b1_prim_buffer");

    let src = r#"-module(prim_buffer).
-export([on_load/0]).
-on_load(on_load/0).
on_load() -> not_ok.
"#;
    let erl = dir.join("prim_buffer.erl");
    std::fs::write(&erl, src).expect("write prim_buffer.erl");
    let status = std::process::Command::new(&erlc)
        .arg("-o")
        .arg(&dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for synthetic prim_buffer");

    let mut sched = sched_with_code_path(&dir);
    let module_idx = sched.atom_table().intern("prim_buffer").expect("intern");

    let result = sched.ensure_module_loaded(&module_idx);

    assert!(
        result.is_ok(),
        "ensure_module_loaded(prim_buffer) must succeed with B1 short-circuit: {result:?}"
    );
    assert!(result.unwrap(), "must report loaded=true");
    assert!(
        sched.module_table().contains_key(&module_idx),
        "prim_buffer must be visible after load -- B1 short-circuit must have fired"
    );
}
