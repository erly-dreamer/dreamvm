//! Trapping BIFs reached through the `apply_fun` machinery -- B-CT-TRAP and the
//! HO-BIF-callback trap-resume divergence it surfaced.
//!
//! ## Two shapes, one root question: does a trapping BIF complete when the call
//! stack has no real caller frame, only the `apply_fun` continuation?
//!
//! A Common Test testcase body runs as a spawned fun and tail-calls into io
//! (`io:format(...)`, a `call_ext_only` that traps for the io_request round-
//! trip). The backlog (`docs/process/backlog.md` §10) filed B-CT-TRAP: such a
//! tail-call previously raised `UnsupportedInstruction { opcode: 0, name:
//! "trap_from_top_level_tail_call" }` -> the scheduler PANICKED, blocking every
//! io-producing CT testcase.
//!
//! Reducing the real shapes against the dispatcher showed TWO distinct cases:
//!
//! 1. **Spawned fun (empty call stack).** `spawn(Fun)` (`make_fun3` +
//!    `erlang:spawn/1`) decomposes the closure into a `SpawnIntent::Mfa { module
//!    = closure.module, function = closure.function, args = env }` (see
//!    `dreamvm-bif-erlang::bif_spawn_opt_2`): the child runs the closure's
//!    generated function as an ORDINARY MFA with an EMPTY call stack -- exactly
//!    OTP's `spawn_opt(F, O) -> spawn_opt(erlang, apply, [F, []], O)` lowering.
//!    A trapping tail BIF here hits the empty-stack arm, handled by
//!    `trap_terminating_top_level` (the entry-MFA fix already covered by
//!    `top_level_trapping_tail_call.rs`). `go/1` below drives the CHILD to
//!    completion, proving the same fix covers a fun reached through `spawn/1`.
//!
//! 2. **HO-BIF callback (empty call stack + live `pending_apply_fun`).** A native
//!    higher-order BIF (`ets:foldl/3`, `lists:filtermap/2`, ...) returns
//!    `NativeOutcome::ApplyFunCall` and runs the closure body on its own preemptible
//!    slot, tracking the fold/map continuation in `pending_apply_fun` (NOT a
//!    frame on the call stack). When the callback traps (a blocking-I/O BIF like
//!    `prim_file:sync`), it resumes at `ip+1` with the body's own frame unwound,
//!    so the closure's terminal `return` / tail-BIF-pop reaches the EMPTY-stack
//!    arm while the continuation still lives in `pending_apply_fun`. The
//!    pre-fix `None` arms `Halt`ed the process after the FIRST trapping element,
//!    abandoning the rest of the fold: `ets:foldl` over 3 elements with a
//!    trapping callback returned `1` where **C BEAM returns `3`** -- a silent
//!    BEAM-compat divergence. The fix routes every empty-stack /
//!    sentinel-on-stack terminal through `return_terminal`, which resumes the HO
//!    continuation (`handle_sentinel_with_pending_apply_fun`) when
//!    `pending_apply_fun` is non-empty and only `Halt`s a genuine top-level
//!    return; `trap_terminating_top_level` arms the
//!    `resume_via_sentinel_return` one-shot (not `terminate_on_resume`) when a
//!    continuation is pending, so the wake threads the BIF result back into the
//!    fold.
//!
//! ## Fixtures
//!
//! ```erlang
//! %% Shape 1 -- spawned fun whose body tail-calls a trapping BIF.
//! go(Path) ->
//!     {Child, Ref} = spawn_monitor(fun() ->
//!         {ok, Fd} = prim_file:open(Path, [write]),
//!         prim_file:sync(Fd)
//!     end),
//!     receive {'DOWN', Ref, process, Child, R} -> R end.  %% == child exit reason
//!
//! %% Shape 2 -- HO BIF (ets:foldl) whose callback traps; the differential.
//! fold(Path) ->
//!     {ok, Fd} = prim_file:open(Path, [write]),
//!     T = ets:new(t, [ordered_set]),
//!     ets:insert(T, {1, a}), ets:insert(T, {2, b}), ets:insert(T, {3, c}),
//!     ets:foldl(fun(_O, Acc) -> prim_file:sync(Fd), Acc + 1 end, 0, T).  %% C BEAM: 3
//! ```
//!
//! `prim_file:sync/1` is the least-setup trapping BIF (one child-owned open Fd,
//! no socket / group-leader dance). Raw file descriptors are controller-bound,
//! so the spawned process opens its own descriptor before making the tail call.
//! The BIF traps via `dreamvm-bif-file::sync` -> `trap_io` ->
//! `spawn_blocking(fsync)` once the per-slot pid attribution is live. The harness
//! drives a multi-thread runtime + the explicit `run_one` loop so the fsync
//! future actually resolves (the current-thread `Vm` runtime never drives the
//! spawned blocking task).
//!
//! ## OTP references
//!
//! - `erts/preloaded/src/prim_file.erl` -- `sync/1` -> `sync_nif` (NIF).
//! - `erts/preloaded/src/erlang.erl` -- `spawn_opt/2` lowering to `apply(F,[])`.
//! - `lib/stdlib/src/ets.erl` -- `foldl/3`.
//! - C BEAM oracle for shape 2: `ets:foldl(fun(_,A) -> file:sync(Fd), A+1 end,
//!   0, T)` over a 3-row table returns `3` (run against OTP 29.0.5).
//!
//! ## Skips when the pinned toolchain is not installed
//!
//! `mise install` provisions OTP 29.0.5. Without `mise` the test prints a SKIP
//! line and exits clean.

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
/// `run_one` loop's `resume_completed_traps` polls it and unparks the process.
/// The drain budget tolerates the transient "all parked" window while the fsync
/// future is in flight.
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn charlist(s: &str) -> Term {
    s.as_bytes().iter().rev().fold(Term::nil(), |acc, &b| {
        Term::cons(Term::int(i64::from(b)), acc)
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn charlist(s: &str) -> erly_etf::Term {
    erly_etf::Term::List {
        elements: s.bytes().map(erly_etf::Term::SmallInteger).collect(),
        tail: Box::new(erly_etf::Term::Nil),
    }
}

fn build_sched(
    dir: &Path,
) -> (
    Scheduler,
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
) {
    let mut sched = Scheduler::new(AtomTable::default(), dreamvm::build_bif_table());
    sched.code_path_mut().add_pathz(dir.to_path_buf());
    let bytes = std::fs::read(dir.join("trap_probe.beam")).expect("read probe .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse probe");
    let module: DreamModule = lower(&repr, &dreamvm::build_bif_table()).expect("lower probe");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("portable test module activates");
    (sched, module)
}

/// Spawn `function/1(probe_path)` and drive it to exit.
fn run_probe(dir: &Path, function: &str, probe_path: &str) -> Result<ExitValue, String> {
    let (mut sched, module) = build_sched(dir);
    let f = sched
        .atom_table()
        .intern(function)
        .unwrap_or_else(|_| panic!("intern {function}"));
    #[cfg(feature = "term-heap-kernel-migration")]
    let entry_point = sched
        .prepare_selected_direct_entry(f, &[charlist(probe_path)])
        .expect("prepare selected path argument");
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let entry_point = EntryPoint {
        function: f,
        args: vec![charlist(probe_path)],
    };
    let entry = sched.spawn_activated_module(module, entry_point, SpawnOpts::default());
    drive_to_exit(&mut sched, &entry)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn as_atom(value: &ExitValue) -> Option<String> {
    match value.view() {
        ReprView::Atom(a) => Some(a.atom().as_str().to_owned()),
        _ => None,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn as_atom(value: &ExitValue) -> Option<String> {
    value
        .as_portable_atom()
        .map(|atom| atom.as_str().to_owned())
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn as_int(value: &ExitValue) -> Option<i64> {
    match value.view() {
        ReprView::Int(n) => Some(n),
        _ => None,
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn as_int(value: &ExitValue) -> Option<i64> {
    value.as_portable_small()
}

#[test]
fn trapping_bif_in_spawned_fun_tail_position_completes_normal() {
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
            eprintln!("SKIP spawned_fun_trapping_tail_call: {error}");
            return;
        }
    };

    let dir = unique_tmpdir("trapping-tail-apply-fun");
    let probe_file = dir.join("sync_target.txt");
    std::fs::write(&probe_file, b"contents to fsync\n").expect("write probe file");
    let probe_path = probe_file.to_string_lossy().into_owned();

    compile(
        &erlc,
        &dir,
        "trap_probe",
        "-module(trap_probe).\n\
         -export([go/1, go_nontail/1, fold/1]).\n\
         go(Path) ->\n\
             {Child, Ref} = spawn_monitor(fun() ->\n\
                 {ok, Fd} = prim_file:open(Path, [write]),\n\
                 prim_file:sync(Fd)\n\
             end),\n\
             receive {'DOWN', Ref, process, Child, R} -> R end.\n\
         go_nontail(Path) ->\n\
             {Child, Ref} = spawn_monitor(fun() ->\n\
                 {ok, Fd} = prim_file:open(Path, [write]),\n\
                 prim_file:sync(Fd),\n\
                 ok\n\
             end),\n\
             receive {'DOWN', Ref, process, Child, R} -> R end.\n\
         fold(Path) ->\n\
             {ok, Fd} = prim_file:open(Path, [write]),\n\
             T = ets:new(t, [ordered_set]),\n\
             ets:insert(T, {1, a}),\n\
             ets:insert(T, {2, b}),\n\
             ets:insert(T, {3, c}),\n\
             ets:foldl(fun(_O, Acc) -> prim_file:sync(Fd), Acc + 1 end, 0, T).\n",
    );

    // Shape 1 (B-CT-TRAP headline): a spawned fun opens its controller-bound
    // descriptor, then tail-calls a trapping BIF with an empty call stack.
    // Pre-fix the child PANICKED the scheduler (UnsupportedInstruction
    // trap_from_top_level_tail_call). The parent monitors the child and returns
    // the DOWN reason, so the parent's exit value IS the child's exit reason --
    // it must be `normal`.
    match run_probe(&dir, "go", &probe_path) {
        Ok(value) => assert_eq!(
            as_atom(&value).as_deref(),
            Some("normal"),
            "spawned-fun tail-trap: child must exit `normal`, got {value:?}"
        ),
        Err(e) => panic!(
            "spawned-fun tail-trap did not complete: {e}\n\
             A panic (UnsupportedInstruction trap_from_top_level_tail_call) means the \
             top-level tail-BIF trap had no resume path."
        ),
    }

    // Shape 1 regression guard: the trapping call is NON-tail, so the child runs
    // it with a real frame and must keep working, exiting `normal`.
    match run_probe(&dir, "go_nontail", &probe_path) {
        Ok(value) => assert_eq!(
            as_atom(&value).as_deref(),
            Some("normal"),
            "spawned-fun non-tail trap: child must exit `normal`, got {value:?}"
        ),
        Err(e) => panic!("spawned-fun non-tail trap (regression guard) did not complete: {e}"),
    }

    // Shape 2 (HEADLINE differential, the genuinely-reachable bug): a trapping
    // BIF inside an `ets:foldl/3` callback. Pre-fix DREAM returned `1` (the fold
    // terminated after the first trapping element); C BEAM returns `3`. Post-fix
    // the continuation is threaded back across each trap+resume and the fold
    // completes -- DREAM returns `3`, matching the captured C BEAM oracle.
    match run_probe(&dir, "fold", &probe_path) {
        Ok(value) => assert_eq!(
            as_int(&value),
            Some(3),
            "ets:foldl with a trapping callback must complete all 3 elements (C BEAM \
             oracle = 3), got {value:?} -- a value < 3 means the fold terminated early \
             after the first trap (the abandoned-HO-continuation bug)"
        ),
        Err(e) => panic!("ets:foldl with a trapping callback did not complete: {e}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
