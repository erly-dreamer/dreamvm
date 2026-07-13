//! End-to-end proof of typed `#[import]` wrappers against a
//! REAL VM: a `#[beam_module]` targets a `.beam` fixture compiled by the
//! `mise`-pinned OTP 29 `erlc`, and the generated wrapper eval-round-trips a
//! typed value through `Node`. Nothing is stubbed -- the same
//! harness as `node_eval.rs`, driven through the macro surface instead of the
//! raw `Node::eval` call.
//!
//! Skips when the pinned `erlc` is absent, matching the repo's erlc-gated tests.

#![cfg(feature = "beam")]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::SchedulerRuntime;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_nif::{ImportError, beam_module};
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
    pub(super) fn add(a: i64, b: i64) -> i64;

    #[import]
    pub(super) fn gone(x: i64) -> i64;

    #[import]
    pub(super) fn boom() -> i64;

    #[import]
    pub(super) fn deep_undef() -> i64;

    #[import]
    pub(super) fn slow() -> i64;
}

const PROBE_SRC: &str = "\
-module(node_import_probe).
-export([add/2, boom/0, deep_undef/0, slow/0]).
add(A, B) -> A + B.
boom() -> erlang:error({badmatch, undefined}).
deep_undef() -> no_such_module_anywhere:huge_gaping_hole().
slow() -> receive after 5000 -> 0 end.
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

fn boot(dir: &Path, erlc: &Path) -> SchedulerRuntime {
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

    SchedulerRuntime::spawn(sched)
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
    // on a crash-isolated runner through Node and decodes the i64.
    let result = probe::add(vm.node(), 7, 35).expect("import add/2");
    assert_eq!(result, 42);

    drop(vm);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn generated_async_import_round_trips_and_honors_its_timeout() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("async");
    let vm = boot(&dir, &erlc);
    let runtime = tokio::runtime::Runtime::new().expect("test runtime");

    runtime.block_on(async {
        let sum = probe::add_async(vm.node(), 7, 35, std::time::Duration::from_secs(1))
            .await
            .expect("async import add/2");
        assert_eq!(sum, 42);

        let missing = probe::gone_async(vm.node(), 1, std::time::Duration::from_secs(1)).await;
        assert!(matches!(missing, Err(ImportError::Undef { .. })));

        let timed_out = probe::slow_async(vm.node(), std::time::Duration::from_millis(25)).await;
        assert!(matches!(timed_out, Err(ImportError::Timeout)));
    });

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
    // surfaces as Undef -- the BEAM-shaped stale-target contract.
    match probe::gone(vm.node(), 1) {
        Err(ImportError::Undef {
            function, arity, ..
        }) => {
            assert_eq!(function, "gone");
            assert_eq!(arity, 1);
        }
        other => panic!("expected Undef for a missing export, got {other:?}"),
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
        Err(ImportError::Raised(exception)) => {
            let reason = format!("{:?}", exception.reason);
            assert!(
                reason.contains("badmatch"),
                "the callee's own reason must survive: {reason}"
            );
        }
        other => panic!("expected Raised for a callee crash, got {other:?}"),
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
        Err(ImportError::Raised(exception)) => {
            let stacktrace = format!("{:?}", exception.stacktrace);
            assert!(
                stacktrace.contains("no_such_module_anywhere"),
                "the deep undef's own culprit must survive in its stacktrace: {stacktrace}"
            );
        }
        other => panic!("expected Raised for a deep undef, got {other:?}"),
    }

    drop(vm);
    let _ = std::fs::remove_dir_all(&dir);
}
