//! `init:stop/0` drains the run queue before the halt surfaces.
//!
//! OTP's `init:stop/0` is asynchronous (`init.erl:536`: `init ! {stop,stop}`,
//! returns `ok` immediately); the actual halt sits behind init's orderly
//! shutdown walk, which takes many scheduling rounds. The practical effect:
//! every already-runnable process gets its slots first -- in particular the
//! shell's synchronous io round-trip after `q().`, so the `ok` echo and the
//! next prompt reach the tty before the VM exits.
//!
//! DREAM used to surface `RunResult::HaltRequested` at the end of the very
//! slot that called `init:stop`, preempting all pending message-driven io
//! (the REPL's `q().` printed nothing). The scheduler now arms a halt-drain
//! state instead and surfaces the halt when the run queue empties (or a slot
//! budget expires, so a busy-looping process cannot postpone the halt
//! forever).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};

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
        "dreamvm-halt-drain-{tag}-{}-{:?}",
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

/// A process spawned BEFORE `init:stop/0` runs to completion before the
/// halt surfaces. The parent spawns a child, calls `init:stop()`, and
/// exits; the child must still get its slot (two `Exited` results before
/// `HaltRequested`).
#[test]
fn runnable_processes_drain_before_halt_surfaces() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("drain");

    compile(
        &erlc,
        &dir,
        "halt_drain_caller",
        "-module(halt_drain_caller).\n\
         -export([run/0, child/0]).\n\
         run() ->\n\
             spawn(halt_drain_caller, child, []),\n\
             init:stop(),\n\
             parent_done.\n\
         child() ->\n\
             child_done.\n",
    );

    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    sched.code_path_mut().add_pathz(dir.clone());

    let bytes = std::fs::read(dir.join("halt_drain_caller.beam")).expect("read caller .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse caller");
    let module: DreamModule =
        lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower caller");
    sched.register_module(Arc::new(module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let _entry = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut exited = 0usize;
    let mut halt_code = None;
    for _ in 0..4_000 {
        match sched.run_one() {
            RunResult::Exited(..) => exited += 1,
            RunResult::HaltRequested(code) => {
                halt_code = Some(code);
                break;
            }
            RunResult::Drained => {
                panic!("scheduler drained without surfacing the armed halt");
            }
            _ => {}
        }
    }

    assert_eq!(
        halt_code,
        Some(0),
        "init:stop() must surface HaltRequested(0) once the queue drains"
    );
    assert_eq!(
        exited, 2,
        "both the parent and the spawned child must exit before the halt \
         surfaces (the drain gives already-runnable processes their slots)"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:halt/0` (flush=true, the OTP default) must drain pending io before
/// the VM exits -- exactly like `init:stop/0` -- *without* running the
/// application-shutdown walk. This is the BEAM-compat divergence the chunk
/// fixes: before the interpreter's halt intercept, `erlang:halt()` called
/// `std::process::exit(0)` directly, which (a) would tear down this very test
/// binary instead of returning a `RunResult`, and (b) dropped any output a
/// still-runnable process had pending (`io:format("bye~n"), halt().` printed
/// nothing under DREAM but "bye" under OTP).
///
/// The test mirrors `runnable_processes_drain_before_halt_surfaces` but calls
/// `erlang:halt()` instead of `init:stop()`. A child spawned before the halt
/// must still get its slot (two `Exited` before `HaltRequested(0)`). If the
/// intercept regresses to the immediate `process::exit` path, the test binary
/// aborts mid-run rather than asserting -- a loud failure.
///
/// OTP source: `erts/emulator/beam/bif.c` `halt_2` (flush=true ->
/// `erts_halt`); the drain is io-quiescence only, no `init:stop` shutdown.
#[test]
fn erlang_halt_flush_true_drains_before_halt_surfaces() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("erlhalt");

    compile(
        &erlc,
        &dir,
        "erl_halt_caller",
        "-module(erl_halt_caller).\n\
         -export([run/0, child/0]).\n\
         run() ->\n\
             spawn(erl_halt_caller, child, []),\n\
             erlang:halt(),\n\
             parent_done.\n\
         child() ->\n\
             child_done.\n",
    );

    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    sched.code_path_mut().add_pathz(dir.clone());

    let bytes = std::fs::read(dir.join("erl_halt_caller.beam")).expect("read caller .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse caller");
    let module: DreamModule =
        lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower caller");
    sched.register_module(Arc::new(module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let _entry = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut exited = 0usize;
    let mut halt_code = None;
    for _ in 0..4_000 {
        match sched.run_one() {
            RunResult::Exited(..) => exited += 1,
            RunResult::HaltRequested(code) => {
                halt_code = Some(code);
                break;
            }
            RunResult::Drained => {
                panic!("scheduler drained without surfacing the armed halt");
            }
            _ => {}
        }
    }

    assert_eq!(
        halt_code,
        Some(0),
        "erlang:halt() must surface HaltRequested(0) via the flush-drain, not \
         std::process::exit"
    );
    assert_eq!(
        exited, 2,
        "the child spawned before erlang:halt() must drain before the halt \
         surfaces (flush=true gives runnable processes their slots)"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:halt(Status)` with an integer status (flush=true by default) must
/// surface that exact code through the drain. Guards the status-to-exit-code
/// path of the intercept distinctly from the `halt/0` default.
#[test]
fn erlang_halt_integer_status_surfaces_code() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("erlhaltcode");

    compile(
        &erlc,
        &dir,
        "erl_halt_code",
        "-module(erl_halt_code).\n\
         -export([run/0]).\n\
         run() ->\n\
             erlang:halt(7),\n\
             unreachable.\n",
    );

    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    sched.code_path_mut().add_pathz(dir.clone());

    let bytes = std::fs::read(dir.join("erl_halt_code.beam")).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse");
    let module: DreamModule =
        lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower");
    sched.register_module(Arc::new(module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let _entry = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut halt_code = None;
    for _ in 0..4_000 {
        match sched.run_one() {
            RunResult::HaltRequested(code) => {
                halt_code = Some(code);
                break;
            }
            RunResult::Drained => panic!("drained without surfacing the armed halt"),
            _ => {}
        }
    }

    assert_eq!(
        halt_code,
        Some(7),
        "erlang:halt(7) must surface HaltRequested(7) via the flush-drain"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// R5 shared halt cell: a halt published into the VM-global cell by some
/// *other* agent (at N>1, a sibling scheduler that ran `init:stop`) is observed
/// by a scheduler's slot-entry poll and surfaces `HaltRequested`, even though
/// this scheduler never set its own local `pending_halt`. This is the path that
/// becomes load-bearing at the R6 N>1 flip: a scheduler that did not run the
/// halt learns of it solely through the shared cell.
///
/// Constructed (no `.beam` needed): the test drives a long-running spinner so
/// the scheduler keeps slotting, publishes the halt via `request_global_halt`
/// (the public face of the cell), and asserts the next slots wind down to
/// `HaltRequested` with the published code. At N=1 this is the same scheduler,
/// but the assertion proves the poll arms a drain from the *cell* (not from a
/// local `pending_halt`), which is exactly the sibling-observation contract.
#[test]
fn shared_halt_cell_poll_surfaces_halt_without_local_pending() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("sharedhalt");

    // A tight tail-recursive spinner: it yields each slot (reduction budget)
    // and re-enqueues, so the run queue never empties on its own. The ONLY way
    // this loop ends is the halt-cell poll arming a drain whose backstop
    // surfaces the halt.
    compile(
        &erlc,
        &dir,
        "spinner_loop",
        "-module(spinner_loop).\n\
         -export([run/0]).\n\
         run() -> run().\n",
    );

    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    sched.code_path_mut().add_pathz(dir.clone());

    let bytes = std::fs::read(dir.join("spinner_loop.beam")).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse");
    let module: DreamModule =
        lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower");
    sched.register_module(Arc::new(module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let _entry = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Run a few slots so the spinner is genuinely live and yielding, with NO
    // halt pending: the scheduler must keep yielding, never halt.
    for _ in 0..3 {
        match sched.run_one() {
            RunResult::Yielded(_) => {}
            other => panic!("spinner must yield each slot before any halt; got {other:?}"),
        }
    }

    // Publish a halt into the shared cell (simulating a sibling scheduler's
    // `init:stop` at N>1). This call did NOT set any local `pending_halt`.
    assert!(
        sched.request_global_halt(3),
        "the first global-halt request must win"
    );

    // The slot-entry poll now arms a drain; the spinner never lets the queue
    // empty, so the HALT_DRAIN_SLOT_BUDGET backstop surfaces the halt.
    let mut halt_code = None;
    for _ in 0..200_000 {
        match sched.run_one() {
            RunResult::HaltRequested(code) => {
                halt_code = Some(code);
                break;
            }
            RunResult::Yielded(_) => {}
            RunResult::Drained => panic!("a live spinner must not drain"),
            other => panic!("unexpected slot result: {other:?}"),
        }
    }

    assert_eq!(
        halt_code,
        Some(3),
        "the shared halt cell's code (3) must surface via the slot-entry poll, \
         even though this scheduler set no local pending_halt"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:halt()` invoked through a *dynamic* `apply(M, F, [])` (variable
/// M/F) must also route through the flush-drain. This is the path that
/// actually matters for the REPL: `erl_eval` evaluates every shell call via
/// `apply`, and a variable M/F compiles to `{apply_last, ...}` rather than the
/// literal `call_ext_only` that constant-folds at compile time.
///
/// `erlang:halt/{0,1,2}` is a registered BIF, so the apply opcode resolves the
/// static BIF body *before* the runtime intercept; without the apply-site halt
/// guard the drain is bypassed and the test binary aborts via the immediate
/// `process::exit` (no `test result` line is printed -- a loud failure).
///
/// The module passes the module/function atoms as runtime arguments so `erlc`
/// cannot fold the dynamic call into a literal `call_ext` (OTP 29 folds
/// literal-module dynamic calls).
#[test]
fn erlang_halt_via_dynamic_apply_drains_before_halt_surfaces() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.1 not installed");
        return;
    };
    let dir = unique_tmpdir("erlhaltapply");

    compile(
        &erlc,
        &dir,
        "erl_halt_apply",
        "-module(erl_halt_apply).\n\
         -export([run/0, go/2, child/0]).\n\
         run() ->\n\
             go(erlang, halt).\n\
         go(M, F) ->\n\
             spawn(erl_halt_apply, child, []),\n\
             apply(M, F, []),\n\
             parent_done.\n\
         child() ->\n\
             child_done.\n",
    );

    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    sched.code_path_mut().add_pathz(dir.clone());

    let bytes = std::fs::read(dir.join("erl_halt_apply.beam")).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse");
    let module: DreamModule =
        lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new()).expect("lower");
    sched.register_module(Arc::new(module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let _entry = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut exited = 0usize;
    let mut halt_code = None;
    for _ in 0..4_000 {
        match sched.run_one() {
            RunResult::Exited(..) => exited += 1,
            RunResult::HaltRequested(code) => {
                halt_code = Some(code);
                break;
            }
            RunResult::Drained => panic!("drained without surfacing the armed halt"),
            _ => {}
        }
    }

    assert_eq!(
        halt_code,
        Some(0),
        "apply(erlang, halt, []) must surface HaltRequested(0) via the \
         flush-drain, not std::process::exit (the apply path resolves the \
         static BIF first)"
    );
    assert_eq!(
        exited, 2,
        "the child spawned before apply(erlang, halt, []) must drain before \
         the halt surfaces"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
