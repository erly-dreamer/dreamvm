//! End-to-end proof of a typed `#[import]` (v0.8 C4, `06-imports.md`) against a
//! REAL VM: a `#[beam_module]` targets a `.beam` fixture compiled by the
//! `mise`-pinned OTP 29 `erlc`, and the generated wrapper eval-round-trips a
//! typed value through the `Node` `ImportHost`. Nothing is stubbed -- the same
//! harness as `node_eval.rs`, driven through the macro surface instead of the
//! raw `Node::eval` call.
//!
//! Skips when the pinned `erlc` is absent, matching the repo's erlc-gated tests.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::HeadlessVm;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_nif::{ImportError, ImportInfraError, beam_module};
use dreamvm_sched::Scheduler;

// The imported BEAM surface. `add/2` is exported by the fixture; `gone/1` is
// declared here but NOT exported by the module -- the stale-target case.
// `boom/0` crashes with a reason CONTAINING the atom `undefined`, and
// `deep_undef/0` hits an undef in a DIFFERENT module: both must classify as
// Raised, never as the import target's own Undef (the classifier is
// structural, not a string match).
#[beam_module("node_import_probe")]
mod probe {
    #[import]
    fn add(a: i64, b: i64) -> i64;

    #[import]
    fn gone(x: i64) -> i64;

    #[import]
    fn boom() -> i64;

    #[import]
    fn deep_undef() -> i64;
}

const PROBE_SRC: &str = "\
-module(node_import_probe).
-export([add/2, boom/0, deep_undef/0]).
add(A, B) -> A + B.
boom() -> erlang:error({badmatch, undefined}).
deep_undef() -> no_such_module_anywhere:huge_gaping_hole().
";

fn erlc_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let erlc = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1/bin/erlc");
    erlc.is_file().then_some(erlc)
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-node-imports-{tag}-{}-{:?}",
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

fn boot(dir: &Path, erlc: &Path) -> HeadlessVm {
    let erl = dir.join("node_import_probe.erl");
    std::fs::write(&erl, PROBE_SRC).expect("write .erl");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for node_import_probe");

    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    let bytes = std::fs::read(dir.join("node_import_probe.beam")).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse .beam");
    let module: DreamModule =
        lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower");
    sched.register_module(Arc::new(module));

    HeadlessVm::spawn(sched)
}

#[test]
fn eval_rung_import_round_trips_typed_against_a_real_beam() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("roundtrip");
    let vm = boot(&dir, &erlc);

    // The generated `probe::add` encodes (7, 35), evals node_import_probe:add/2
    // on a crash-isolated runner via the Node ImportHost, and decodes the i64.
    let result = probe::add(vm.node(), 7, 35).expect("import add/2");
    assert_eq!(result, 42);

    drop(vm);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_missing_export_surfaces_as_import_error_undef() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("undef");
    let vm = boot(&dir, &erlc);

    // node_import_probe:gone/1 is not exported: the runner raises undef, which
    // surfaces through the composite error as Eval(Undef) -- the BEAM-shaped
    // stale-target contract, one `?` away from a caller.
    match probe::gone(vm.node(), 1) {
        Err(ImportError::Eval(ImportInfraError::Undef {
            function, arity, ..
        })) => {
            assert_eq!(function, "gone");
            assert_eq!(arity, 1);
        }
        other => panic!("expected Eval(Undef) for a missing export, got {other:?}"),
    }

    drop(vm);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_crash_reason_containing_undefined_is_not_misclassified_as_undef() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("boom");
    let vm = boot(&dir, &erlc);

    // boom/0 raises {badmatch, undefined}. The target exists and ran, so this
    // is the callee's own exception, never a stale-target Undef.
    match probe::boom(vm.node()) {
        Err(ImportError::Eval(ImportInfraError::Raised(exception))) => {
            let reason = format!("{:?}", exception.reason);
            assert!(
                reason.contains("badmatch"),
                "the callee's own reason must survive: {reason}"
            );
        }
        other => panic!("expected Eval(Raised) for a callee crash, got {other:?}"),
    }

    drop(vm);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_undef_deeper_in_the_callee_is_the_callees_crash_not_a_stale_target() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("deep-undef");
    let vm = boot(&dir, &erlc);

    // deep_undef/0 EXISTS and runs, then calls a missing module: the undef
    // names no_such_module_anywhere, not the import's own target, so the
    // structural classifier must report the callee's crash.
    match probe::deep_undef(vm.node()) {
        Err(ImportError::Eval(ImportInfraError::Raised(exception))) => {
            let stacktrace = format!("{:?}", exception.stacktrace);
            assert!(
                stacktrace.contains("no_such_module_anywhere"),
                "the deep undef's own culprit must survive in its stacktrace: {stacktrace}"
            );
        }
        other => panic!("expected Eval(Raised) for a deep undef, got {other:?}"),
    }

    drop(vm);
    let _ = std::fs::remove_dir_all(&dir);
}
