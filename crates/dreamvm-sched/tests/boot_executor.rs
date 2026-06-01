//! v0.5 Phase 2 (ADR 0011): end-to-end proof of the OTP-path `.boot`-script
//! executor. A synthetic `.boot` script primLoads a real `.beam` module
//! compiled by the `mise`-pinned OTP `erlc`, then `apply`s a function in it;
//! the executor drives the scheduler synchronously and the apply'd MFA runs
//! to normal exit.
//!
//! This proves the seam: `BootExecutor` (in `dreamvm-sched`) implementing
//! `BootContext` (from `dreamvm-code-server`) drives `Scheduler::ensure_module_loaded`
//! / `Scheduler::spawn` / `Scheduler::run_one` -- the same machinery the
//! Phase 3-5 empirical loop will exercise against a real OTP `start.boot`.
//!
//! Skipped (not failed) when `erlc` is not on disk; the `acceptance` cfg or
//! a `mise install` cures it locally and CI ensures it.

#![cfg(feature = "otp-interp-boot")]

use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::{
    BootInstruction, BootScript, KernelProcessEntry as CsKernelProcessEntry,
};
use dreamvm_sched::{BootExecError, BootExecutor, Scheduler};
use erly_symbols::Atom;

/// Locate the `mise`-pinned OTP `erlc` (mise.toml: erlang 28.3). Returns
/// `None` when not installed -- the calling test skips cleanly.
fn erlc_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let erlc = Path::new(&home).join(".local/share/mise/installs/erlang/28.3/bin/erlc");
    erlc.is_file().then_some(erlc)
}

/// Compile a tiny `.erl` source to `<dir>/<name>.beam` via `erlc`.
fn compile(erlc: &Path, dir: &Path, name: &str, src: &str) {
    let erl = dir.join(format!("{name}.erl"));
    std::fs::write(&erl, src).expect("write .erl source");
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
        "dreamvm-phase2-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&p).expect("mkdir tmp");
    p
}

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("ascii atom")
}

/// Build a minimal `BootScript` with the closed instruction set the executor
/// recognises. Tests skip the ETF encode/decode roundtrip: that path is
/// exercised by `dreamvm-code-server::boot`'s own parse tests.
fn make_script(instructions: Vec<BootInstruction>) -> BootScript {
    BootScript {
        name: "phase2_test".into(),
        version: "1.0".into(),
        instructions,
    }
}

/// Phase 2 end-to-end: primLoad a real `.beam` module, then `apply` a function
/// in it. The apply'd MFA runs to normal exit; the executor returns Ok.
#[test]
fn phase2_executor_drives_prim_load_and_apply_end_to_end() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 28.3 not installed");
        return;
    };
    let dir = unique_tmpdir("apply");

    compile(
        &erlc,
        &dir,
        "boot_apply_target",
        "-module(boot_apply_target).\n-export([go/0]).\ngo() -> ok.\n",
    );

    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    sched.code_path_mut().add_pathz(dir.clone());

    let script = make_script(vec![
        BootInstruction::PreLoaded(vec![]),
        BootInstruction::KernelLoadCompleted,
        BootInstruction::PrimLoad(vec![atom("boot_apply_target")]),
        BootInstruction::Apply(dreamvm_code_server::ApplyEntry {
            module: atom("boot_apply_target"),
            function: atom("go"),
            args: vec![],
        }),
    ]);

    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("phase2: prim_load + apply must succeed end-to-end");

    let _ = std::fs::remove_dir_all(&dir);
}

/// primLoad of a module not on the code path surfaces a typed `PrimLoad` error
/// (NoFile). The boot stops at the failing instruction; subsequent directives
/// do not run.
#[test]
fn phase2_executor_surfaces_primload_nofile_loudly() {
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());

    let script = make_script(vec![BootInstruction::PrimLoad(vec![atom(
        "module_that_does_not_exist_anywhere",
    )])]);

    let err = BootExecutor::new(&mut sched).run(&script).unwrap_err();
    match err {
        BootExecError::PrimLoad { module, reason } => {
            assert_eq!(module, "module_that_does_not_exist_anywhere");
            // The boot driver's `code:ensure_loaded(M)` intercept returns
            // `{error, nofile}` on a missing file (matching OTP
            // `code.erl::ensure_loaded/1` which returns the same shape from
            // `code_server::handle_call`); the executor surfaces the reason
            // verbatim from the driver's exit envelope.
            assert!(
                reason.contains("nofile"),
                "prim_load NoFile must surface a nofile reason, got: {reason}"
            );
        }
        other => panic!("expected BootExecError::PrimLoad, got {other:?}"),
    }
}

/// An `apply` whose MFA crashes (raises) surfaces a typed `ApplyFailed`. The
/// boot stops at the failing instruction.
#[test]
fn phase2_executor_surfaces_apply_crash() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 28.3 not installed");
        return;
    };
    let dir = unique_tmpdir("apply-crash");

    compile(
        &erlc,
        &dir,
        "boot_apply_crasher",
        "-module(boot_apply_crasher).\n-export([go/0]).\ngo() -> error(boot_crash_under_test).\n",
    );

    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    sched.code_path_mut().add_pathz(dir.clone());

    let script = make_script(vec![
        BootInstruction::PrimLoad(vec![atom("boot_apply_crasher")]),
        BootInstruction::Apply(dreamvm_code_server::ApplyEntry {
            module: atom("boot_apply_crasher"),
            function: atom("go"),
            args: vec![],
        }),
    ]);

    let err = BootExecutor::new(&mut sched).run(&script).unwrap_err();
    match err {
        BootExecError::ApplyFailed {
            module,
            function,
            arity,
            reason,
        } => {
            assert_eq!(module, "boot_apply_crasher");
            assert_eq!(function, "go");
            assert_eq!(arity, 0);
            // The driver's `Class:Reason:Stack` catch puts the OTP-shaped
            // stacktrace list in the third element of the inner reason
            // tuple. We expect at least the apply'd function's frame
            // (`boot_apply_crasher:go/0`) -- richer chains land as the
            // interpreter starts pushing frames for non-cross-module
            // intermediate calls.
            assert!(
                reason.contains("boot_apply_crasher") && reason.contains("\"go\""),
                "stacktrace must name the raising MFA; got: {reason}"
            );
        }
        other => panic!("expected BootExecError::ApplyFailed, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// An `apply` whose MFA names a function that does not exist on the loaded
/// module surfaces a precise `ApplyFailed` with an "undef" diagnosis -- not a
/// generic "drained while alive" wedge. (DREAM's `Scheduler::spawn` exits
/// non-resolving entry MFAs synchronously, so the spawned pid is dead before
/// the first `run_one`; the executor must detect that at spawn time.)
#[test]
fn phase2_executor_apply_undef_surfaces_dead_on_arrival() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 28.3 not installed");
        return;
    };
    let dir = unique_tmpdir("apply-undef");

    // Module exists, but `nonexistent_function/0` does not.
    compile(
        &erlc,
        &dir,
        "boot_apply_undef",
        "-module(boot_apply_undef).\n-export([present/0]).\npresent() -> ok.\n",
    );

    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    sched.code_path_mut().add_pathz(dir.clone());

    let script = make_script(vec![
        BootInstruction::PrimLoad(vec![atom("boot_apply_undef")]),
        BootInstruction::Apply(dreamvm_code_server::ApplyEntry {
            module: atom("boot_apply_undef"),
            function: atom("nonexistent_function"),
            args: vec![],
        }),
    ]);

    let err = BootExecutor::new(&mut sched).run(&script).unwrap_err();
    match err {
        BootExecError::ApplyFailed {
            module,
            function,
            reason,
            ..
        } => {
            assert_eq!(module, "boot_apply_undef");
            assert_eq!(function, "nonexistent_function");
            assert!(
                reason.contains("undef") || reason.contains("Undef"),
                "non-resolving MFA must surface a 'undef'/Undef reason, got: {reason}"
            );
        }
        other => panic!("expected BootExecError::ApplyFailed, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// Once a `kernelProcess` fails fatally, subsequent script instructions
/// (including `apply`) are no-ops -- the first fatal wins. The trait surface
/// for `kernel_process` returns `()`, so without the fatal-guard in every
/// handler, a failed kernelProcess would silently allow the next directive to
/// proceed. The executor must stop.
#[test]
fn phase2_executor_kernel_process_failure_stops_subsequent_instructions() {
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    // No code path; the kernelProcess module is not on disk -> ModuleNotFound.

    let script = make_script(vec![
        BootInstruction::KernelProcess(CsKernelProcessEntry {
            name: atom("kp_will_fail"),
            module: atom("nonexistent_kp_module"),
            function: atom("loop"),
            args: vec![],
        }),
        // A second instruction that, absent the guard, would try to spawn a
        // pid for a registered name we have not declared. The fatal-guard
        // means this is a no-op.
        BootInstruction::Apply(dreamvm_code_server::ApplyEntry {
            module: atom("nonexistent_apply_module"),
            function: atom("go"),
            args: vec![],
        }),
    ]);

    let err = BootExecutor::new(&mut sched).run(&script).unwrap_err();
    match err {
        BootExecError::KernelProcess { server, .. } => {
            assert_eq!(server, "kp_will_fail");
        }
        // If the guard is missing, the apply runs and we'd see ApplyFailed instead.
        other => panic!(
            "expected BootExecError::KernelProcess from the FIRST failure, got {other:?} \
             (a subsequent instruction is running -- the fatal-guard regressed)"
        ),
    }
}

/// `kernelProcess` directives drive the start MFA and validate the result
/// is `{ok, Pid}` / `{ok, Pid, _Info}` / `Pid` -- the same shape OTP's
/// `init.erl::start_in_kernel/5` checks. Registration is the started MFA's
/// own responsibility (gen_server's `{local, Name}` start arg, or an explicit
/// `register/2` inside the start MFA itself); the boot driver does NOT
/// double-register, matching OTP.
///
/// The `start_link`-shaped MFA used here spawns a long-lived child, registers
/// the child under the server name itself (OTP's `gen_server:start_link(
/// {local, Name}, ...)` does the equivalent internally), and returns
/// `{ok, ChildPid}`. The boot driver returning normally + the registered
/// name resolving to a live pid is the observable success shape.
#[test]
fn phase2_executor_registers_kernel_processes() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 28.3 not installed");
        return;
    };
    let dir = unique_tmpdir("kproc");

    compile(
        &erlc,
        &dir,
        "boot_kp_target",
        "-module(boot_kp_target).\n\
         -export([start_link/0, child/0]).\n\
         start_link() ->\n\
             Pid = spawn(boot_kp_target, child, []),\n\
             true = register(kp_under_test, Pid),\n\
             {ok, Pid}.\n\
         child() -> receive _ -> child() end.\n",
    );

    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());
    sched.code_path_mut().add_pathz(dir.clone());

    let script = make_script(vec![
        BootInstruction::PrimLoad(vec![atom("boot_kp_target")]),
        BootInstruction::KernelProcess(CsKernelProcessEntry {
            name: atom("kp_under_test"),
            module: atom("boot_kp_target"),
            function: atom("start_link"),
            args: vec![],
        }),
    ]);

    BootExecutor::new(&mut sched)
        .run(&script)
        .expect("phase2: kernelProcess apply must succeed");

    // The start MFA self-registered the child under `kp_under_test`; that
    // mirrors a real gen_server `{local, Name}` registration. The
    // boot driver no longer double-registers (OTP-faithful), so the test
    // asserts the *MFA's* registration is observable rather than the
    // driver's.
    let server_idx = sched
        .atom_table()
        .intern("kp_under_test")
        .expect("intern kp_under_test");
    let resolved = sched
        .process_table()
        .whereis_name(&server_idx)
        .expect("the start MFA must self-register `kp_under_test`");
    let pid = match resolved {
        dreamvm_process::RegName::Pid(p) => p,
        other => panic!("expected RegName::Pid, got {other:?}"),
    };
    assert!(
        sched.process_table().get(&pid).is_some(),
        "the registered pid (the child returned via {{ok, ChildPid}}) \
         must still be alive in the process table"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
