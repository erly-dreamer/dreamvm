//! v0.5 Phase 2 batch 5: end-to-end proof of the new
//! `erts_internal:purge_module/2` runtime interception.
//!
//! Drives the BIF from real interpreted Erlang (so the test exercises
//! the full CallExt + CallExtOnly dispatch path, not the function in
//! isolation). Skips cleanly when the `mise`-pinned OTP `erlc` is absent.
//!
//! Expected return values per the v0.5 simplification documented in
//! `dispatch_erts_internal_bif`:
//! - `prepare`          -> `false` (no old generation to purge)
//! - `prepare_on_load`  -> `false` (same)
//! - `abort`            -> `true`  (abort accepted; no state to roll back)
//! - `complete`         -> `true`  (old generation "deleted"; no-op at v0.5)

use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{Repr, Term};

fn erlc_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let erlc = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1/bin/erlc");
    erlc.is_file().then_some(erlc)
}

fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for {name}");
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-phase2b5-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir");
    p
}

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Build a scheduler, lower + register `<caller>.beam`, spawn `caller:run()`,
/// and drive to completion. Returns the entry pid's exit value.
fn drive_caller(dir: &Path, caller: &str) -> Term {
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    sched.code_path_mut().add_pathz(dir.to_path_buf());

    let bytes = std::fs::read(dir.join(format!("{caller}.beam"))).expect("read caller .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse caller");
    let module: DreamModule =
        lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower caller");
    sched.register_module(std::sync::Arc::new(module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..2_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry => return value,
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("entry raised: {err:?}")
            }
            RunResult::Drained => panic!("scheduler drained with no exit"),
            _ => {}
        }
    }
    panic!("entry did not reach a terminal state in 2000 slots")
}

/// `erts_internal:purge_module/2` returns the correct atom for each Op.
///
/// The v0.5 simplification:
/// - `prepare` / `prepare_on_load` -> `false` (nothing to purge)
/// - `abort` / `complete`          -> `true`  (accepted / done)
#[test]
fn erts_internal_purge_module_returns_correct_op_shapes() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("purge-module");

    compile(
        &erlc,
        &dir,
        "erts_internal_purge_test",
        "-module(erts_internal_purge_test).\n\
         -export([run/0]).\n\
         run() ->\n\
             Prepare        = erts_internal:purge_module(some_module, prepare),\n\
             PrepOnLoad     = erts_internal:purge_module(some_module, prepare_on_load),\n\
             Abort          = erts_internal:purge_module(some_module, abort),\n\
             Complete       = erts_internal:purge_module(some_module, complete),\n\
             {Prepare, PrepOnLoad, Abort, Complete}.\n",
    );

    let value = drive_caller(&dir, "erts_internal_purge_test");

    let Repr::Tuple(elems) = &value.0 else {
        panic!("expected 4-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 4, "expected 4 elements, got {value:?}");

    let atom_str = |t: &Term| match &t.0 {
        Repr::Atom(a) => a.atom().as_str().to_owned(),
        other => panic!("expected atom, got {other:?}"),
    };

    // prepare -> false (no old generation)
    assert_eq!(
        atom_str(&elems[0]),
        "false",
        "purge_module(_, prepare) must return false at v0.5"
    );
    // prepare_on_load -> false
    assert_eq!(
        atom_str(&elems[1]),
        "false",
        "purge_module(_, prepare_on_load) must return false at v0.5"
    );
    // abort -> true
    assert_eq!(
        atom_str(&elems[2]),
        "true",
        "purge_module(_, abort) must return true at v0.5"
    );
    // complete -> true
    assert_eq!(
        atom_str(&elems[3]),
        "true",
        "purge_module(_, complete) must return true at v0.5"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erts_internal:purge_module/2` raises `badarg` for an unknown Op atom.
#[test]
fn erts_internal_purge_module_unknown_op_raises_badarg() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("purge-module-bad-op");

    compile(
        &erlc,
        &dir,
        "erts_internal_purge_bad_op",
        "-module(erts_internal_purge_bad_op).\n\
         -export([run/0]).\n\
         run() ->\n\
             try erts_internal:purge_module(some_module, not_a_valid_op) of\n\
                 V -> {unexpected, V}\n\
             catch\n\
                 error:badarg -> caught_badarg\n\
             end.\n",
    );

    let value = drive_caller(&dir, "erts_internal_purge_bad_op");
    match &value.0 {
        Repr::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "caught_badarg",
            "unknown Op must raise badarg"
        ),
        other => panic!("expected caught_badarg atom, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erts_internal:purge_module/2` raises `badarg` for a non-atom module arg.
#[test]
fn erts_internal_purge_module_non_atom_module_raises_badarg() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("purge-module-bad-mod");

    compile(
        &erlc,
        &dir,
        "erts_internal_purge_bad_mod",
        "-module(erts_internal_purge_bad_mod).\n\
         -export([run/0]).\n\
         run() ->\n\
             try erts_internal:purge_module(42, prepare) of\n\
                 V -> {unexpected, V}\n\
             catch\n\
                 error:badarg -> caught_badarg\n\
             end.\n",
    );

    let value = drive_caller(&dir, "erts_internal_purge_bad_mod");
    match &value.0 {
        Repr::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "caught_badarg",
            "non-atom module must raise badarg"
        ),
        other => panic!("expected caught_badarg atom, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
