//! End-to-end proof of the `Node` handle's `eval` surface against a REAL VM
//! running on a background scheduler thread -- the shape an off-VM embedder
//! (the persistent embedded boot, a tokio service) uses.
//!
//! The scheduler runs on its own thread (a stripped-down `drive_scheduler`
//! loop: `run_one` + idle-park, no distribution / signals). The test thread is
//! the off-VM caller: it holds a `Node`, evaluates a REAL `.beam` fixture
//! compiled by the `mise`-pinned OTP 29 `erlc`, and gets the typed result back.
//! Nothing is stubbed.
//!
//! Skips when the pinned `erlc` is absent, matching the repo's other erlc-gated
//! tests.

#![cfg(feature = "beam")]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{EvalError, SchedulerRuntime};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_nif::ExceptionClass;
use dreamvm_sched::Scheduler;
use dreamvm_term::ReprView;

fn erlc_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let erlc = Path::new(&home).join(".local/share/mise/installs/erlang/29.0.1/bin/erlc");
    erlc.is_file().then_some(erlc)
}

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-node-eval-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir");
    p
}

const PROBE_SRC: &str = "\
-module(node_eval_probe).
-export([add/2, boom/0, stuck/0]).
add(A, B) -> A + B.
boom() -> erlang:error(byebye).
stuck() -> receive after infinity -> ok end.
";

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Compile the probe, build a scheduler with it loaded, and boot it persistently
/// via `SchedulerRuntime` -- the exact off-VM embedding shape (`SchedulerRuntime::spawn` is
/// the productized form of this test's own harness).
fn boot(dir: &Path, erlc: &Path) -> SchedulerRuntime {
    let erl = dir.join("node_eval_probe.erl");
    std::fs::write(&erl, PROBE_SRC).expect("write .erl");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc failed for node_eval_probe");

    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    let bytes = std::fs::read(dir.join("node_eval_probe.beam")).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse .beam");
    let module: DreamModule =
        lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower");
    sched.register_module(Arc::new(module));

    SchedulerRuntime::spawn(sched)
}

#[test]
fn eval_blocking_runs_a_real_mfa_and_decodes_the_value() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("blocking-value");
    let vm = boot(&dir, &erlc);

    // add(7, 35) == 42, evaluated off-VM and decoded into an i64.
    let result: i64 = vm
        .node()
        .eval_blocking("node_eval_probe", "add", &[7_i64, 35])
        .expect("eval add/2");
    assert_eq!(result, 42);

    drop(vm);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn eval_blocking_preserves_exception_class_reason_and_stacktrace() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("blocking-crash");
    let vm = boot(&dir, &erlc);

    // boom() raises error:byebye. The public error retains all three BEAM
    // exception fields rather than rendering the exit reason to a string.
    let outcome: Result<i64, EvalError> =
        vm.node()
            .eval_blocking("node_eval_probe", "boom", &[] as &[i64]);
    match outcome {
        Err(EvalError::Raised(exception)) => {
            assert_eq!(exception.class, ExceptionClass::Error);
            let reason: erly_symbols::Atom = exception.reason.decode().expect("atom reason");
            assert_eq!(reason.as_str(), "byebye");
            assert!(
                matches!(
                    exception.stacktrace.borrow().raw().view(),
                    ReprView::Cons(..)
                ),
                "error-class eval should preserve a non-empty stacktrace"
            );
        }
        other => panic!("expected EvalError::Raised, got {other:?}"),
    }

    drop(vm);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn eval_async_runs_a_real_mfa_and_decodes_the_value() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("async-value");
    let vm = boot(&dir, &erlc);

    let result: i64 = vm
        .node()
        .eval(
            "node_eval_probe",
            "add",
            &[40_i64, 2],
            Duration::from_secs(5),
        )
        .await
        .expect("eval add/2");
    assert_eq!(result, 42);

    drop(vm);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn eval_async_times_out_and_kills_a_stuck_runner() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("async-timeout");
    let vm = boot(&dir, &erlc);

    // stuck() parks forever: the caller-owned timeout fires, cancels the runner,
    // and returns EvalError::Timeout.
    let outcome: Result<i64, EvalError> = vm
        .node()
        .eval(
            "node_eval_probe",
            "stuck",
            &[] as &[i64],
            Duration::from_millis(150),
        )
        .await;
    assert!(
        matches!(outcome, Err(EvalError::Timeout)),
        "a stuck eval must time out, got {outcome:?}"
    );

    drop(vm);
    let _ = std::fs::remove_dir_all(&dir);
}
