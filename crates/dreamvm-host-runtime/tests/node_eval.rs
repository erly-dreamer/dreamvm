//! End-to-end proof of the `Node` handle's `eval` surface against a REAL VM
//! running on a background scheduler thread -- the shape an off-VM embedder
//! (the persistent headless boot, a tokio service) uses.
//!
//! The scheduler runs on its own thread (a stripped-down `drive_scheduler`
//! loop: `run_one` + idle-park, no distribution / signals). The test thread is
//! the off-VM caller: it holds a `Node`, evaluates a REAL `.beam` fixture
//! compiled by the `mise`-pinned OTP 29 `erlc`, and gets the typed result back.
//! Nothing is stubbed.
//!
//! Skips when the pinned `erlc` is absent, matching the repo's other erlc-gated
//! tests.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_host_runtime::{EvalError, Node};
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_sched::{RunResult, Scheduler};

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
boom() -> erlang:exit(byebye).
stuck() -> receive after infinity -> ok end.
";

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// A DREAM VM running on a background scheduler thread, with a `Node` handle into
/// it. Dropping it stops the thread and joins.
struct BackgroundVm {
    node: Node,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl BackgroundVm {
    fn boot(dir: &Path, erlc: &Path) -> Self {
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

        // Build the Node BEFORE the scheduler moves onto its thread (the handle
        // clones the senders it needs off `&self`).
        let node = Node::new(sched.eval_handle());

        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("test-scheduler".into())
            .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
            .spawn(move || {
                let mut sched = sched;
                while !stop_thread.load(Ordering::Relaxed) {
                    // Idle: park briefly so an arriving eval op wakes us within the
                    // backstop rather than busy-spinning a core.
                    if let RunResult::Drained = sched.run_one() {
                        sched.park_for_io_public(1);
                    }
                }
            })
            .expect("spawn scheduler thread");

        Self {
            node,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for BackgroundVm {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[test]
fn eval_blocking_runs_a_real_mfa_and_decodes_the_value() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("blocking-value");
    let vm = BackgroundVm::boot(&dir, &erlc);

    // add(7, 35) == 42, evaluated off-VM and decoded into an i64.
    let result: i64 = vm
        .node
        .eval_blocking("node_eval_probe", "add", &[7_i64, 35])
        .expect("eval add/2");
    assert_eq!(result, 42);

    drop(vm);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn eval_blocking_surfaces_a_crash_as_a_typed_error() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skip: pinned erlc not installed");
        return;
    };
    let dir = unique_tmpdir("blocking-crash");
    let vm = BackgroundVm::boot(&dir, &erlc);

    // boom() raises: the runner's {'EXIT', byebye} surfaces as EvalError::Crashed
    // through the same reply route.
    let outcome: Result<i64, EvalError> =
        vm.node
            .eval_blocking("node_eval_probe", "boom", &[] as &[i64]);
    match outcome {
        Err(EvalError::Crashed { reason }) => {
            assert!(
                reason.contains("byebye"),
                "reason should name byebye: {reason}"
            );
        }
        other => panic!("expected EvalError::Crashed, got {other:?}"),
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
    let vm = BackgroundVm::boot(&dir, &erlc);

    let result: i64 = vm
        .node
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
    let vm = BackgroundVm::boot(&dir, &erlc);

    // stuck() parks forever: the caller-owned timeout fires, cancels the runner,
    // and returns EvalError::Timeout.
    let outcome: Result<i64, EvalError> = vm
        .node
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
