//! v0.6 G1: on_load hook actual execution.
//!
//! Chain S Phase 1: persistent_term is now per-VM, not process-global.
//! Tests use sched.persistent_term_table() instead of the global diag_get/reset_for_test.

use std::path::PathBuf;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{Repr, Term};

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
    let mut sched = Scheduler::new(AtomTable::default(), bif_table_with_persistent_term());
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

    let result = drive_to_exit(&mut sched, &entry_pid);

    assert_eq!(
        result,
        Term(Repr::Int(42)),
        "auto-loaded on_load module must return 42"
    );

    let key = Term::atom(erly_symbols::Atom::from_utf8(b"on_load_ok_key").expect("atom"));
    let stored = dreamvm_persistent_term::diag_get(&key, sched.persistent_term_table());
    assert!(
        stored.is_some(),
        "on_load side effect must be visible after auto-load"
    );
}
