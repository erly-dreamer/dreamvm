#![cfg(feature = "beam")]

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
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, HaltKind, RunResult, Scheduler};

fn fixture_bif_table() -> BifTable {
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    table
}

fn fixture_scheduler() -> Scheduler {
    let table = fixture_bif_table();
    let bytes = dreamvm_test_fixtures::otp_fixture_bytes("erlang")
        .expect("the pinned OTP erlang wrapper module is present");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse OTP erlang support module");
    let module = lower(&repr, &table).expect("lower OTP erlang support module");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), table).expect("qualified test VM clock");
    scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate actual OTP halt and spawn-monitor wrappers");
    scheduler
}

fn exception_description(error: dreamvm_sched::SchedulerRunError) -> String {
    match error {
        dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) => format!(
            "class={:?}, reason_atom={:?}, exception={exception:?}",
            exception.class(),
            exception
                .reason()
                .as_portable_atom()
                .map(|atom| atom.as_str().to_owned()),
        ),
        other => format!("{other:?}"),
    }
}

fn erlc_path() -> Option<PathBuf> {
    let erlc = dreamvm_test_toolchain::OtpInstallation::discover()
        .ok()?
        .executable("erlc")
        .ok()?;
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

/// A process spawned BEFORE `init:stop/0` runs to completion before the
/// halt surfaces. The parent spawns a child, calls `init:stop()`, and
/// exits; the child must still get its slot (two `Exited` results before
/// `HaltRequested`).
#[test]
fn runnable_processes_drain_before_halt_surfaces() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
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

    let mut sched = fixture_scheduler();
    // init:stop/0 is the real preloaded wrapper, which sends to registered
    // init. Bring up the shipped relay before this test's parent and child;
    // BootExecutor consumes setup exits before the assertions below begin.
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("the compiler's pinned OTP installation remains available");
    let init_bytes = std::fs::read(
        otp.app_ebin("erts")
            .expect("pinned preloaded module directory")
            .join("init.beam"),
    )
    .expect("read actual pinned OTP init wrapper");
    let init_repr = dreamvm_loader::parse_beam(&init_bytes).expect("parse actual OTP init");
    let init_module = lower(&init_repr, &fixture_bif_table()).expect("lower actual OTP init");
    sched
        .activate_portable_module(Arc::new(init_module))
        .expect("activate actual init:stop wrapper");
    dreamvm_sched::BootExecutor::new(&mut sched)
        .with_apply_slot_budget(16)
        .run(&dreamvm_code_server::BootScript {
            name: "halt-drain-init-relay".into(),
            version: "1".into(),
            instructions: vec![dreamvm_code_server::BootInstruction::Apply(
                dreamvm_code_server::ApplyEntry {
                    module: erly_symbols::Atom::known("dreamvm_user_io"),
                    function: erly_symbols::Atom::known("ensure_init_relay"),
                    args: vec![],
                },
            )],
        })
        .expect("park the genuine registered init relay before the caller");
    sched.code_path_mut().add_pathz(dir.clone());

    let bytes = std::fs::read(dir.join("halt_drain_caller.beam")).expect("read caller .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse caller");
    let module: DreamModule = lower(&repr, &fixture_bif_table()).expect("lower caller");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("halt fixture activates");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let _entry = sched.spawn_activated_module(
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

/// `erlang:halt/0` (flush=true, the OTP default) stops scheduling processes at
/// the halt site. It is NOT `init:stop/0`, and this is the difference between
/// them.
///
/// OTP's `erts_halt` flags every run queue `ERTS_RUNQ_FLG_HALTING`, and from
/// that point "no processes will be scheduled, only ports"
/// (`erts/emulator/beam/erl_process.c`, the `erts_halt` header comment). The
/// flush contract in `erts/preloaded/src/erlang.erl` is a closed list --
/// output, port exit signals, async threads, NIF on-halt callbacks, atexit
/// handlers -- and running more Erlang is not on it. So a process spawned
/// before the halt never gets a slot.
///
/// This test previously asserted the opposite: that the child DID drain, on
/// the reasoning that flush=true had to protect pending output. Flushing is
/// real, but it is the emulator's job, not something earned by giving Erlang
/// processes more slots -- `io:format` is synchronous, so output handed over
/// before the halt survives without them. Read against a live OTP the old
/// assertion was measurably wrong: a busy process kept running for seconds
/// past a halt under DREAM and stopped immediately under OTP.
///
/// The other half of the original concern still stands and is still asserted:
/// `erlang:halt()` must surface a `RunResult` rather than calling
/// `std::process::exit` directly, which would tear down this very test binary
/// instead of returning. Output survival is covered end-to-end by the escript
/// differential in `dreamvm-cli/tests/dream_halt_semantics_diff.rs`.
#[test]
fn erlang_halt_stops_scheduling_processes_at_the_halt_site() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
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

    let mut sched = fixture_scheduler();
    sched.code_path_mut().add_pathz(dir.clone());

    let bytes = std::fs::read(dir.join("erl_halt_caller.beam")).expect("read caller .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse caller");
    let module: DreamModule = lower(&repr, &fixture_bif_table()).expect("lower caller");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("halt fixture activates");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let _entry = sched.spawn_activated_module(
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
        "erlang:halt() must surface HaltRequested(0) as a RunResult, not call \
         std::process::exit"
    );
    assert_eq!(
        exited, 0,
        "the child spawned before erlang:halt() must NOT get a slot: OTP flags \
         the run queues ERTS_RUNQ_FLG_HALTING and schedules only ports from the \
         halt site onward. The halting parent leaves through the halt path \
         rather than as an Exited result, so neither process reports one"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erlang:halt(Status)` with an integer status (flush=true by default) must
/// surface that exact code through the drain. Guards the status-to-exit-code
/// path of the intercept distinctly from the `halt/0` default.
#[test]
fn erlang_halt_integer_status_surfaces_code() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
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

    let mut sched = fixture_scheduler();
    sched.code_path_mut().add_pathz(dir.clone());

    let bytes = std::fs::read(dir.join("erl_halt_code.beam")).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse");
    let module: DreamModule = lower(&repr, &fixture_bif_table()).expect("lower");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("halt fixture activates");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let _entry = sched.spawn_activated_module(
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
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("sharedhalt");

    // A real yielding spinner keeps the queue nonempty. This test observes
    // the completed-slot backstop, so each slot yields explicitly rather than
    // spending an entire instruction budget before advancing that scalar.
    // The immediate-halt spinner below still consumes its full slot budget.
    compile(
        &erlc,
        &dir,
        "spinner_loop",
        "-module(spinner_loop).\n\
         -export([run/0]).\n\
         run() -> erlang:yield(), run().\n",
    );

    let mut sched = fixture_scheduler();
    sched.code_path_mut().add_pathz(dir.clone());

    let bytes = std::fs::read(dir.join("spinner_loop.beam")).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse");
    let module: DreamModule = lower(&repr, &fixture_bif_table()).expect("lower");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("spinner fixture activates");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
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
        sched.request_global_halt(3, HaltKind::Drain),
        "the first global-halt request must win"
    );

    // The slot-entry poll now arms a drain; the spinner never lets the queue
    // empty, so the HALT_DRAIN_SLOT_BUDGET backstop surfaces the halt.
    let mut halt_code = None;
    let mut completed_yields = 0;
    for _ in 0..200_000 {
        match sched.run_one() {
            RunResult::HaltRequested(code) => {
                halt_code = Some(code);
                break;
            }
            RunResult::Yielded(pid) => {
                assert_eq!(pid, entry, "only the spinner runs during this drain");
                completed_yields += 1;
            }
            RunResult::Waiting(pid) => {
                // Closing code/literal publishers can require prefix service
                // between authored yields. This private park does not spend a
                // completed-slot backstop unit or block on a guest receive.
                assert_eq!(pid, entry, "only the spinner may need prefix service");
                let (status, service_wait, pending_trap) = sched
                    .test_with_resident(&pid, |process| {
                        (
                            process.status.clone(),
                            process.synchronous_port_call,
                            process.pending_trap.is_some(),
                        )
                    })
                    .expect("the serviced spinner remains resident");
                assert_eq!(status, dreamvm_process::ProcessStatus::Waiting);
                assert!(service_wait, "a guest receive must not replace the spinner");
                assert!(!pending_trap, "the spinner has no asynchronous trap");
            }
            RunResult::Drained => panic!("a live spinner must not drain"),
            other => panic!("unexpected slot result: {other:?}"),
        }
    }

    assert!(
        completed_yields > 1,
        "draining must keep running the spinner before its backstop halts"
    );
    assert_eq!(
        halt_code,
        Some(3),
        "the shared halt cell's code (3) must surface via the slot-entry poll, \
         even though this scheduler set no local pending_halt"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The sibling half of the halt-kind split: a scheduler that learns of an
/// `erlang:halt` through the shared cell must stop handing out process slots
/// too, not merely start draining toward the backstop.
///
/// OTP flags EVERY run queue `ERTS_RUNQ_FLG_HALTING`, not just the one
/// belonging to the scheduler that ran the halt, so a sibling running a busy
/// process must not give it another slot either. This is the same setup as
/// `shared_halt_cell_poll_surfaces_halt_without_local_pending` above -- a live
/// spinner that never lets the run queue empty -- but published as
/// `HaltKind::Immediate`. The distinguishing assertion is the slot budget: the
/// drain path needs `HALT_DRAIN_SLOT_BUDGET` (100k) slots to reach the
/// backstop, so surfacing within a handful of slots is only possible if the
/// kind was honoured.
#[test]
fn shared_halt_cell_immediate_kind_surfaces_without_burning_the_backstop() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("sharedhaltnow");

    compile(
        &erlc,
        &dir,
        "spinner_now",
        "-module(spinner_now).\n\
         -export([run/0]).\n\
         run() -> run().\n",
    );

    let mut sched = fixture_scheduler();
    sched.code_path_mut().add_pathz(dir.clone());

    let bytes = std::fs::read(dir.join("spinner_now.beam")).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse");
    let module: DreamModule = lower(&repr, &fixture_bif_table()).expect("lower");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("spinner fixture activates");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let _entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    for _ in 0..3 {
        match sched.run_one() {
            RunResult::Yielded(_) => {}
            other => panic!("spinner must yield each slot before any halt; got {other:?}"),
        }
    }

    assert!(
        sched.request_global_halt(9, HaltKind::Immediate),
        "the first global-halt request must win"
    );

    // Deliberately far below HALT_DRAIN_SLOT_BUDGET: reaching the halt inside
    // this budget is the whole assertion. A drain would still be counting down
    // when this loop gives up.
    let mut halt_code = None;
    let mut slots = 0usize;
    for _ in 0..64 {
        slots += 1;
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
        Some(9),
        "an Immediate halt published by a sibling must surface at the next \
         slot-entry poll. Still spinning after {slots} slots means the kind was \
         dropped and the sibling armed a drain instead"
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
fn erlang_halt_via_dynamic_apply_also_stops_scheduling_processes() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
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

    let mut sched = fixture_scheduler();
    sched.code_path_mut().add_pathz(dir.clone());

    let bytes = std::fs::read(dir.join("erl_halt_apply.beam")).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse");
    let module: DreamModule = lower(&repr, &fixture_bif_table()).expect("lower");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("halt fixture activates");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let _entry = sched.spawn_activated_module(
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
        "apply(erlang, halt, []) must surface HaltRequested(0) as a RunResult, \
         not std::process::exit (the apply path resolves the static BIF first)"
    );
    assert_eq!(
        exited, 0,
        "the child spawned before apply(erlang, halt, []) must NOT get a slot: \
         reaching halt dynamically does not make it a drain"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// GAP-12: `erlang:halt/0,1` must terminate the *calling* process at the halt
/// site -- no bytecode after the `halt` call in the caller may run. OTP's
/// `halt_2` never returns to its caller (`erts_halt` proceeds to the OS exit
/// after the flush); the calling process is stopped where it called `halt`.
///
/// DREAM's flush=true drain (the OTP-faithful "let other processes' pending io
/// flush before exit" behaviour) used to also return the atom `ok` to the
/// caller and let it keep executing past its own `halt`. That extra execution
/// is the bug: `dialyzer --version` does `io:format(...), erlang:halt(0)` and
/// DREAM ran on, producing a stray `{badmatch, ok}` from code that was never
/// meant to run.
///
/// Failing-first proof: the caller raises `error(after_halt_ran)` AFTER the
/// `halt`. If the caller runs past the halt site (the bug) the raise surfaces a
/// `RunResult::Exception` with reason `after_halt_ran`. With the fix the caller
/// terminates *at* the halt site (a normal process exit), the raise never runs,
/// and only `HaltRequested(0)` surfaces. The drain still arms, so a process
/// spawned before the halt still gets its slot.
///
/// OTP reference: `erl -noshell -eval 'io:format("x~n"), erlang:halt(0),
/// io:format("AFTER~n")'` prints only "x" -- the caller stops at `halt`.
/// OTP source: `erts/emulator/beam/bif.c` `halt_2` -> `erts_halt` (no
/// `BIF_RET` to the caller).
#[test]
fn erlang_halt_terminates_caller_at_halt_site() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("haltsite");

    // The `error(after_halt_ran)` is dead code per OTP (halt never returns), so
    // it must never execute. If it runs, the process exits abnormally and the
    // run loop sees a `RunResult::Exception` -- the loud failing-first signal.
    compile(
        &erlc,
        &dir,
        "halt_caller_stop",
        "-module(halt_caller_stop).\n\
         -export([run/0, child/0]).\n\
         run() ->\n\
             spawn(halt_caller_stop, child, []),\n\
             erlang:halt(0),\n\
             error(after_halt_ran).\n\
         child() ->\n\
             child_done.\n",
    );

    let mut sched = fixture_scheduler();
    sched.code_path_mut().add_pathz(dir.clone());

    let bytes = std::fs::read(dir.join("halt_caller_stop.beam")).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse");
    let module: DreamModule = lower(&repr, &fixture_bif_table()).expect("lower");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("halt fixture activates");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let _entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut exited = 0usize;
    let mut halt_code = None;
    let mut saw_exception = false;
    for _ in 0..4_000 {
        match sched.run_one() {
            RunResult::Exited(..) => exited += 1,
            RunResult::Exception(..) => saw_exception = true,
            RunResult::HaltRequested(code) => {
                halt_code = Some(code);
                break;
            }
            RunResult::Drained => panic!("drained without surfacing the armed halt"),
            _ => {}
        }
    }

    assert!(
        !saw_exception,
        "the caller must terminate AT the halt site: the `error(after_halt_ran)` \
         after `erlang:halt(0)` must never run (no RunResult::Exception)"
    );
    assert_eq!(
        halt_code,
        Some(0),
        "erlang:halt(0) must still surface HaltRequested(0)"
    );
    assert_eq!(
        exited, 0,
        "the caller is removed at the halt site and the slot reports the halt \
         itself rather than an exit, and the child spawned before the halt \
         never gets a slot -- so no RunResult::Exited is produced at all. What \
         this test is really pinning is `saw_exception` above: the caller must \
         not run the code after its own halt"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// GAP-12, the precise `dialyzer --version` reproduction: a pattern match on
/// the result of `erlang:halt(0)` that would fail if the caller ran past the
/// halt site. With the pre-fix bug, `erlang:halt(0)` returned the atom `ok`, so
/// `other = erlang:halt(0)` raised `{badmatch, ok}` -- exactly the stray
/// dialyzer error. With the fix the caller halts before the match runs, so no
/// `{badmatch, ok}` is ever produced.
///
/// Failing-first proof: with the bug a `RunResult::Exception` (reason
/// `{badmatch, ok}`) surfaces; with the fix only `HaltRequested(0)` surfaces.
#[test]
fn erlang_halt_no_badmatch_ok_from_caller_continuation() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("haltbadmatch");

    compile(
        &erlc,
        &dir,
        "halt_badmatch",
        "-module(halt_badmatch).\n\
         -export([run/0]).\n\
         run() ->\n\
             other = erlang:halt(0).\n",
    );

    let mut sched = fixture_scheduler();
    sched.code_path_mut().add_pathz(dir.clone());

    let bytes = std::fs::read(dir.join("halt_badmatch.beam")).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse");
    let module: DreamModule = lower(&repr, &fixture_bif_table()).expect("lower");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("halt fixture activates");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let _entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut halt_code = None;
    let mut saw_exception = false;
    for _ in 0..4_000 {
        match sched.run_one() {
            RunResult::Exception(..) => saw_exception = true,
            RunResult::HaltRequested(code) => {
                halt_code = Some(code);
                break;
            }
            RunResult::Drained => panic!("drained without surfacing the armed halt"),
            _ => {}
        }
    }

    assert!(
        !saw_exception,
        "the caller must halt before the `other = ...` match runs: no \
         {{badmatch, ok}} (the dialyzer --version stray error)"
    );
    assert_eq!(
        halt_code,
        Some(0),
        "erlang:halt(0) must surface HaltRequested(0) via the flush-drain"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A genuine OTP higher-order wrapper must stop at its first halt callback.
/// The explicit yield lets the child finish before the Immediate halt; the
/// invalid second callback argument and trailing error must never execute.
#[test]
fn erlang_halt_in_otp_ho_wrapper_stops_callback_loop() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("hohalt");

    compile(
        &erlc,
        &dir,
        "ho_halt_caller",
        "-module(ho_halt_caller).\n\
         -export([run/0, child/0]).\n\
         run() ->\n\
             {Child, Ref} = spawn_monitor(ho_halt_caller, child, []),\n\
             receive {'DOWN', Ref, process, Child, normal} -> ok end,\n\
             lists:filtermap(fun erlang:halt/1, [0, bad]),\n\
             error(after_halt_ran).\n\
         child() ->\n\
             child_done.\n",
    );

    let mut sched = fixture_scheduler();
    // filtermap is the genuine OTP wrapper; its external halt fun resolves
    // through the production erlang selected-call boundary.
    let lists = dreamvm_test_fixtures::otp_fixture_bytes("lists")
        .expect("pinned OTP lists wrapper is present");
    let lists = dreamvm_loader::parse_beam(lists).expect("parse OTP lists wrapper");
    let lists = lower(&lists, &fixture_bif_table()).expect("lower OTP lists wrapper");
    sched
        .activate_portable_module(Arc::new(lists))
        .expect("activate real filtermap wrapper");
    sched.code_path_mut().add_pathz(dir.clone());

    let bytes = std::fs::read(dir.join("ho_halt_caller.beam")).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse");
    let module: DreamModule = lower(&repr, &fixture_bif_table()).expect("lower");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("halt fixture activates");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let _entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut exited = 0usize;
    let mut halt_code = None;
    let mut saw_exception = false;
    for _ in 0..4_000 {
        match sched.run_one() {
            RunResult::Exited(..) => exited += 1,
            RunResult::Exception(..) => saw_exception = true,
            RunResult::HaltRequested(code) => {
                halt_code = Some(code);
                break;
            }
            RunResult::Drained => panic!("drained without surfacing the armed halt"),
            _ => {}
        }
    }

    assert!(
        !saw_exception,
        "the native HO BIF must stop after the callback requests halt, without \
         scrutinizing the placeholder result or reaching the invalid second element"
    );
    assert_eq!(
        halt_code,
        Some(0),
        "erlang:halt(0) inside lists:filtermap/2 must still surface HaltRequested(0)"
    );
    assert_eq!(
        exited, 1,
        "the exact pre-halt DOWN establishes the child exit once; no process slot \
         or further callback may run after the Immediate halt"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// BEAM-compat: `erlang:halt/0,1` must NOT deliver DOWN or EXIT signals to
/// monitors/links of the halting process.
///
/// OTP semantics: `erts_halt` / `erts_exit` in C BEAM bypass the per-process
/// exit teardown entirely -- the VM is going away, so no per-process signal
/// propagation runs. A `spawn_monitor`-er that monitors a process calling
/// `halt/0` NEVER receives a DOWN message before the OS exit.
///
/// DREAM bug: before this fix, `DispatchStep::Halt` produced `Ok(term)` from
/// `finalize_step`, which the scheduler handled as a normal process exit by
/// calling `exit_process(Normal)`. That propagated DOWN signals to monitors --
/// including the Elixir `Kernel.CLI.exec_fun` `spawn_monitor`-er, which
/// printed `** (EXIT from #PID<...>) normal` to stderr.
///
/// Failing-first proof: the observer `spawn_monitor`s the halter and blocks in
/// a receive with NO timeout. With the bug, the observer receives a DOWN,
/// unblocks, and returns `got_down` before `HaltRequested` surfaces -- so
/// `exited` reaches 2. With the fix, no DOWN is delivered; the observer stays
/// parked (Waiting) when `HaltRequested(0)` surfaces -- so only 1 `Exited`
/// (the halter) appears.
///
/// OTP source: `erts/emulator/beam/bif.c` `halt_2` -> `erts_halt` or
/// `erts_exit`: neither calls `erts_do_exit_process`, so the halt-caller's
/// monitors and links receive no signals.
#[test]
fn halt_caller_must_not_deliver_down_to_monitor_observer() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("haltdown");

    // The observer spawn_monitors the halter, then checks for DOWN with a 0ms
    // timeout (so it does not block the scheduler test loop indefinitely).
    // The halter calls erlang:halt(0). OTP delivers NO DOWN before VM exits.
    // Blocking receive (no `after` clause): the observer stays parked until it
    // receives a DOWN message. With the halt fix, no DOWN is ever delivered, so
    // the observer remains Waiting when HaltRequested surfaces. Only the halter
    // exits before HaltRequested; exited == 1.
    //
    // An `after 0` would cause the observer to exit via the timeout arm
    // (returned `stayed_blocked`) regardless of whether DOWN arrived, making
    // exited == 2 in both the buggy and fixed cases -- it could not distinguish
    // "observer got DOWN" from "observer timed out".
    compile(
        &erlc,
        &dir,
        "halt_no_down",
        "-module(halt_no_down).\n\
         -export([observer/0, halter/0]).\n\
         observer() ->\n\
             {Pid, _Ref} = spawn_monitor(halt_no_down, halter, []),\n\
             receive\n\
               {'DOWN', _, process, Pid, _} -> got_down\n\
             end.\n\
         halter() ->\n\
             erlang:halt(0).\n",
    );

    let mut sched = fixture_scheduler();
    sched.code_path_mut().add_pathz(dir.clone());

    let bytes = std::fs::read(dir.join("halt_no_down.beam")).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse");
    let module: DreamModule = lower(&repr, &fixture_bif_table()).expect("lower");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("halt fixture activates");

    let observer_fn = sched
        .atom_table()
        .intern("observer")
        .expect("intern observer");
    let _observer_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: observer_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut exited = 0usize;
    let mut halt_code = None;
    let mut observer_got_down = false;
    for _ in 0..20_000 {
        match sched.run_one() {
            RunResult::Exited(_, _, ref v) => {
                // If the observer returns `got_down`, the DOWN signal was delivered.
                if v.as_portable_atom()
                    .is_some_and(|a| a.as_str() == "got_down")
                {
                    observer_got_down = true;
                }
                exited += 1;
            }
            RunResult::HaltRequested(code) => {
                halt_code = Some(code);
                break;
            }
            RunResult::Drained => panic!("drained without surfacing the armed halt"),
            _ => {}
        }
    }

    assert!(
        !observer_got_down,
        "erlang:halt must NOT deliver DOWN signals to monitors of the halting \
         process -- OTP bypasses per-process exit teardown on halt"
    );
    assert_eq!(
        halt_code,
        Some(0),
        "erlang:halt(0) must surface HaltRequested(0)"
    );
    assert_eq!(
        exited, 0,
        "no process reports an exit before HaltRequested surfaces. The halter \
         is removed at the halt site and its slot reports the halt itself; the \
         observer must stay parked in its receive. A spurious DOWN would \
         unblock the observer and show up here as a count of 1"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// Regression guard: a normally-exiting process MUST still deliver DOWN to
/// its monitors. The halt fix must not suppress signal delivery for non-halt
/// exits.
#[test]
fn normal_exit_must_still_deliver_down_to_monitor_observer() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("normaldown");

    // Use `after 2000` so the observer does not park indefinitely in the
    // single-scheduler test loop (a blocking receive would cause `Drained` when
    // the scheduler empties, but the observer is still Waiting for DOWN --
    // breaking the test loop before the result is captured). The timeout is
    // long enough that in practice DOWN always arrives first: the worker exits
    // in the very next slot. `timeout` as the return value would be a test
    // failure. This is the same pattern `local_spawn_request.rs` uses.
    compile(
        &erlc,
        &dir,
        "normal_exit_down",
        "-module(normal_exit_down).\n\
         -export([observer/0, worker/0]).\n\
         observer() ->\n\
             {Pid, _Ref} = spawn_monitor(normal_exit_down, worker, []),\n\
             receive\n\
               {'DOWN', _, process, Pid, normal} -> got_normal_down\n\
             after 2000 -> timeout\n\
             end.\n\
         worker() ->\n\
             done.\n",
    );

    let mut sched = fixture_scheduler();
    sched.code_path_mut().add_pathz(dir.clone());

    let bytes = std::fs::read(dir.join("normal_exit_down.beam")).expect("read .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse");
    let module: DreamModule = lower(&repr, &fixture_bif_table()).expect("lower");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("normal-exit fixture activates");

    let observer_fn = sched
        .atom_table()
        .intern("observer")
        .expect("intern observer");
    let _observer_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: observer_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut observer_return = None;
    // Drive through Drained states: the observer is parked on `receive ... after
    // 2000`. `expire_timers` runs at the top of each `run_one`, so looping
    // through Drained slots eventually fires the timer. Do NOT break on Drained.
    for _ in 0..200_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, ref v) if pid == _observer_pid => {
                if let Some(a) = v.as_portable_atom() {
                    observer_return = Some(a.as_str().to_string());
                }
                break;
            }
            RunResult::Exception(pid, err) if pid == _observer_pid => {
                panic!("observer raised: {}", exception_description(err))
            }
            RunResult::HaltRequested(_) => break,
            _ => {}
        }
    }

    assert_eq!(
        observer_return.as_deref(),
        Some("got_normal_down"),
        "a normally-exiting monitored process MUST deliver DOWN to its observers;          the halt fix must NOT suppress normal exit signals"
    );
}
