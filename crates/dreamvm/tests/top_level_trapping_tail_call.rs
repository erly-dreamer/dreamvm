//! Top-level bare tail-call into a trapping BIF.
//!
//! ## What this proves
//!
//! OTP compiles a function whose LAST expression is a call to a trapping BIF
//! into a bare `call_ext_only` (the tail-call form, no surrounding allocate /
//! return frame). At the TOP LEVEL -- i.e. the call stack is empty when the
//! `call_ext_only` runs -- BEAM's saved CP is the process-exit continuation:
//! the BIF traps, the scheduler reschedules the process, and the resume
//! "returns" into that CP, terminating the process with the BIF's result.
//!
//! DREAM previously raised `InterpError::UnsupportedInstruction { name:
//! "trap_from_top_level_tail_call" }` here: the `Deallocate + CallExtOnly`
//! left an empty call stack, so the static-BIF Trap arm found no frame to
//! resume into. The fix arms a `terminate_on_resume` one-shot and parks with
//! `InterpError::Trapped`; on wake, the slot-entry check terminates the
//! process with the resolved trap result -- the OTP CP-return semantics.
//!
//! ## Fixture shape
//!
//! ```erlang
//! run(Path) ->
//!     {ok, Fd} = prim_file:open(Path, [write]),
//!     sync_tail(Fd).            %% local tail call -> deallocate run's frame
//! sync_tail(Fd) -> prim_file:sync(Fd).   %% bare call_ext_only, empty Y-stack
//! ```
//!
//! `run/1` is the spawn entry (empty call stack). `prim_file:open/2` returns and
//! restores the entry's empty stack; the local tail call to `sync_tail/1`
//! (`call_last` -> deallocate + call) leaves the stack empty; `sync_tail/1`'s
//! body is a bare `call_ext_only` to `prim_file:sync/1`, which traps (fsync via
//! a blocking task). With the stack empty there is no caller frame -- this is
//! the exact bug shape. `prim_file:sync/1` is the least-setup trapping BIF in
//! the tree (one open Fd, no socket/listener dance).
//!
//! ## OTP references
//!
//! - `erts/preloaded/src/prim_file.erl:290` -- `sync/1` -> `sync_nif` (NIF).
//! - `prim_file:sync/1` traps in DREAM via `dreamvm-bif-file::sync` ->
//!   `trap_io` -> `spawn_blocking(fsync)` (`crates/dreamvm-bif-file/src/
//!   sync_datasync.rs`).
//! - BEAM tail-BIF CP semantics: `erts/emulator/beam/jit/.../call_ext_only`
//!   stores the CP; a trapping BIF (`BIF_TRAP*`) reschedules and returns into it.
//!
//! ## Toolchain requirement
//!
//! The test uses the OTP selected by `DREAM_OTP_ROOT` or the `erl` on `PATH`.
//! When neither source provides `erlc`, it prints a skip notice and exits.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_ir::{DreamModule, lower};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::ExitReason;
use dreamvm_process::SpawnOpts;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_sched::EntryPoint;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_sched::SchedulerExitReason as ExitReason;
use dreamvm_sched::{RunResult, Scheduler};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};
use dreamvm_test_toolchain::OtpInstallation;

fn unique_tmpdir(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "dreamvm-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmpdir");
    p
}

fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
    let status = Command::new(erlc)
        .arg("-o")
        .arg(dir)
        .arg(&erl)
        .status()
        .expect("spawn erlc");
    assert!(status.success(), "erlc compilation of {name}.erl failed");
}

/// Drive the scheduler until `entry` exits, returning its exit value.
///
/// `prim_file:sync/1`'s trap future resolves on a tokio worker thread; the
/// `run_one` loop's `resume_completed_traps` polls it and unparks the process,
/// which then hits the top-level terminate one-shot. The drain budget tolerates
/// the transient "all parked" window while the fsync future is in flight.
#[cfg(feature = "term-heap-kernel-migration")]
type ExitValue = dreamvm_term::OwnedTerm;
#[cfg(not(feature = "term-heap-kernel-migration"))]
type ExitValue = Term;

fn drive_to_exit(sched: &mut Scheduler, entry: &dreamvm_term::Pid) -> Result<ExitValue, String> {
    let mut consecutive_drains = 0;
    let mut parked_ms = 0u32;
    for _ in 0..200_000 {
        match sched.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if &pid == entry => {
                return Ok(value);
            }
            RunResult::Exited(pid, reason, _) if &pid == entry => {
                return Err(format!("entry exited abnormally: {reason:?}"));
            }
            RunResult::Exception(pid, exc) if &pid == entry => {
                return Err(format!("entry raised: {exc:?}"));
            }
            RunResult::Drained => {
                // The in-flight fsync leaves the run queue empty while work is
                // still outstanding. Wait on it rather than spin-yielding: a
                // yield is not a wake, so the budget is a race against host I/O.
                if parked_ms < 5_000 && sched.park_for_pending_trap(1) {
                    parked_ms += 1;
                    continue;
                }
                consecutive_drains += 1;
                if consecutive_drains > 5_000 {
                    return Err("scheduler drained: entry never resumed (trap stuck)".into());
                }
                std::thread::yield_now();
            }
            _ => {
                consecutive_drains = 0;
            }
        }
    }
    Err("entry did not complete within 200_000 slots".into())
}

#[test]
fn trapping_bif_in_top_level_tail_position_terminates_with_result() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("build tokio multi-thread runtime");
    rt.block_on(async { inner() });
}

fn inner() {
    let erlc = match OtpInstallation::discover().and_then(|otp| otp.executable("erlc")) {
        Ok(erlc) => erlc,
        Err(error) => {
            eprintln!("SKIP top_level_trapping_tail_call: {error}");
            return;
        }
    };

    let dir = unique_tmpdir("top-level-trapping-tail");
    let probe_file = dir.join("sync_target.txt");
    std::fs::write(&probe_file, b"contents to fsync\n").expect("write probe file");
    let probe_path = probe_file.to_string_lossy().into_owned();

    // run/1 opens (returns, restores empty stack) then LOCAL-tail-calls
    // sync_tail/1, whose body is a bare prim_file:sync(Fd) -- a trapping BIF in
    // top-level tail position with an empty call stack.
    compile(
        &erlc,
        &dir,
        "trap_tail_probe",
        "-module(trap_tail_probe).\n\
         -export([run/1, sync_tail/1]).\n\
         run(Path) ->\n\
             {ok, Fd} = prim_file:open(Path, [write]),\n\
             sync_tail(Fd).\n\
         sync_tail(Fd) -> prim_file:sync(Fd).\n",
    );

    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    sched.code_path_mut().add_pathz(dir.clone());

    let bytes = std::fs::read(dir.join("trap_tail_probe.beam")).expect("read probe .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse probe");
    let module: DreamModule = lower(&repr, &dreamvm::build_bif_table()).expect("lower probe");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("portable test module activates");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    // Build the path as an Erlang charlist (a list of integer codepoints), the
    // shape `prim_file:open/2` expects for a filename argument.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let path_term = probe_path
        .as_bytes()
        .iter()
        .rev()
        .fold(Term::nil(), |acc, &b| {
            Term::cons(Term::int(i64::from(b)), acc)
        });
    #[cfg(feature = "term-heap-kernel-migration")]
    let path_term = erly_etf::Term::List {
        elements: probe_path
            .bytes()
            .map(erly_etf::Term::SmallInteger)
            .collect(),
        tail: Box::new(erly_etf::Term::Nil),
    };
    #[cfg(feature = "term-heap-kernel-migration")]
    let entry_point = sched
        .prepare_selected_direct_entry(run_fn, &[path_term])
        .expect("prepare selected path argument");
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let entry_point = EntryPoint {
        function: run_fn,
        args: vec![path_term],
    };
    let entry = sched.spawn_activated_module(module, entry_point, SpawnOpts::default());

    match drive_to_exit(&mut sched, &entry) {
        Ok(value) => {
            // prim_file:sync(Fd) -> ok; the top-level tail-call terminated the
            // process with that result. Before the fix this raised
            // UnsupportedInstruction("trap_from_top_level_tail_call").
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            match value.view() {
                ReprView::Atom(a) => assert_eq!(
                    a.atom().as_str(),
                    "ok",
                    "prim_file:sync(Fd) in top-level tail position must terminate \
                     the process with `ok`, got {value:?}"
                ),
                other => panic!("top-level trapping tail-call must yield atom `ok`, got {other:?}"),
            }
            #[cfg(feature = "term-heap-kernel-migration")]
            assert_eq!(
                value.as_portable_atom().map(erly_symbols::Atom::as_str),
                Some("ok"),
                "top-level trapping tail-call must yield atom `ok`, got {value:?}"
            );
        }
        Err(e) => panic!(
            "top-level trapping tail-call did not complete: {e}\n\
             A raise here (UnsupportedInstruction trap_from_top_level_tail_call) \
             means the empty-stack trap had no resume frame."
        ),
    }
    let _ = std::fs::remove_dir_all(&dir);
}
