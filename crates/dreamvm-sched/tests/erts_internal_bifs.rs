//! End-to-end proof of the `erts_internal:purge_module/2` runtime
//! interception.
//!
//! Drives the BIF from real interpreted Erlang (so the test exercises
//! the full CallExt + CallExtOnly dispatch path, not the function in
//! isolation). Skips cleanly when the `mise`-pinned OTP `erlc` is absent.
//!
//! The two-version code-server model returns `false` from ordinary `prepare`
//! when there is no old generation and from `prepare_on_load` when the module
//! is not logically registered. No purge token exists in either case, so a
//! following `abort` or `complete` raises `badarg`, matching OTP's process-local
//! purge protocol.

use std::path::{Path, PathBuf};
use std::process::Command;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use erly_etf::Term;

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

/// Build a scheduler, lower + register `<caller>.beam`, spawn `caller:run()`,
/// and drive to completion. Returns the entry pid's exit value.
fn drive_caller(dir: &Path, caller: &str) -> Term {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut sched = Scheduler::new(AtomTable::default(), bifs);
    for name in ["otp/erlang", "otp/erts_internal"] {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("parse actual purge dependency");
        let module = lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
            .expect("lower actual purge dependency");
        sched
            .activate_portable_module(std::sync::Arc::new(module))
            .expect("activate exact purge dependency");
    }
    sched.code_path_mut().add_pathz(dir.to_path_buf());

    let bytes = std::fs::read(dir.join(format!("{caller}.beam"))).expect("read caller .beam");
    let repr = dreamvm_loader::parse_beam(&bytes).expect("parse caller");
    let module: DreamModule =
        lower(&repr, sched.arc_environment().bifs.bif_table.as_ref()).expect("lower caller");
    let module = sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact caller owner");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..2_000 {
        match sched.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                return dreamvm_etf::owned_to_etf(value).expect("portable purge result");
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("purge caller exits abnormally: {reason:?}")
            }
            RunResult::Exception(pid, err) if pid == entry => {
                if let dreamvm_sched::InterpError::OwnedUncaughtException(exception) = err {
                    let (class, flags, reason, stacktrace) = exception.into_parts();
                    panic!(
                        "purge caller raised class={class:?} flags={flags:?} reason={:?} stacktrace={:?}",
                        dreamvm_etf::owned_to_etf(reason).expect("actual exception reason"),
                        dreamvm_etf::owned_to_etf(stacktrace).expect("actual exception stacktrace")
                    );
                }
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
/// Wired to the two-version model; for a never-loaded module, both prepare
/// modes report `false` and terminal operations have no token:
/// - `prepare` -> `false` (no old generation)
/// - `prepare_on_load` -> `false` (no registered module)
/// - `abort` / `complete` -> `badarg` (no prepared token)
#[test]
fn erts_internal_purge_module_returns_correct_op_shapes() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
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
             Abort = try erts_internal:purge_module(some_module, abort) of\n\
                         AbortValue -> {unexpected, AbortValue}\n\
                     catch\n\
                         error:badarg -> caught_badarg\n\
                     end,\n\
             Complete = try erts_internal:purge_module(some_module, complete) of\n\
                            CompleteValue -> {unexpected, CompleteValue}\n\
                        catch\n\
                            error:badarg -> caught_badarg\n\
                        end,\n\
             {Prepare, PrepOnLoad, Abort, Complete}.\n",
    );

    let value = drive_caller(&dir, "erts_internal_purge_test");

    let Term::Tuple(elems) = &value else {
        panic!("expected 4-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 4, "expected 4 elements, got {value:?}");

    let atom_str = |t: &Term| match t {
        Term::Atom(a) => a.as_str().to_owned(),
        other => panic!("expected atom, got {other:?}"),
    };

    // prepare -> false (no old generation)
    assert_eq!(
        atom_str(&elems[0]),
        "false",
        "purge_module(_, prepare) must return false without an old generation"
    );
    // prepare_on_load -> false because the module name is absent.
    assert_eq!(
        atom_str(&elems[1]),
        "false",
        "purge_module(_, prepare_on_load) must return false for an absent module"
    );
    // abort -> badarg because a failed prepare left no process-local token.
    assert_eq!(
        atom_str(&elems[2]),
        "caught_badarg",
        "purge_module(_, abort) must reject a missing prepared token"
    );
    // complete -> badarg for the same absent-token protocol violation.
    assert_eq!(
        atom_str(&elems[3]),
        "caught_badarg",
        "purge_module(_, complete) must reject a missing prepared token"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erts_internal:purge_module/2` raises `badarg` for an unknown Op atom.
#[test]
fn erts_internal_purge_module_unknown_op_raises_badarg() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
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
    match &value {
        Term::Atom(a) => assert_eq!(a.as_str(), "caught_badarg", "unknown Op must raise badarg"),
        other => panic!("expected caught_badarg atom, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erts_internal:purge_module/2` raises `badarg` for a non-atom module arg.
#[test]
fn erts_internal_purge_module_non_atom_module_raises_badarg() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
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
    match &value {
        Term::Atom(a) => assert_eq!(
            a.as_str(),
            "caught_badarg",
            "non-atom module must raise badarg"
        ),
        other => panic!("expected caught_badarg atom, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// erts_internal:breakpoint/4  +  erts_internal:notify_breakpoint_hit/3
// ---------------------------------------------------------------------------
//
// breakpoint/4 remains a compatibility stub which returns `ok` immediately
// and bypasses the blocking receive in its OTP pure-Erlang body. The runtime
// notify_breakpoint_hit/3 route sends the exact debugger event and reports the
// delivery result.
//
// OTP source:
//   `erts/preloaded/src/erts_internal.erl:1183` (breakpoint/4 spec + body)
//   `erts/preloaded/src/erts_internal.erl:1197` (notify_breakpoint_hit/3 spec)

/// `erts_internal:breakpoint/4` returns `ok` for any module/function/arity/line.
///
/// The 4th argument is `Line` (pos_integer), matching the OTP spec.
/// DREAM intercepts the call before the Erlang body executes, so the
/// blocking `receive ResumeRef -> ok end` in the OTP body is never reached.
#[test]
fn erts_internal_breakpoint_returns_ok() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("breakpoint");

    compile(
        &erlc,
        &dir,
        "erts_internal_breakpoint_test",
        "-module(erts_internal_breakpoint_test).\n\
         -export([run/0]).\n\
         run() ->\n\
             erts_internal:breakpoint(some_mod, some_fun, 0, 42).\n",
    );

    let value = drive_caller(&dir, "erts_internal_breakpoint_test");
    match &value {
        Term::Atom(a) => assert_eq!(a.as_str(), "ok", "breakpoint/4 must return ok"),
        other => panic!("expected ok atom, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erts_internal:notify_breakpoint_hit/3` returns `noproc` when no debugger
/// is registered.
///
/// Arguments are `(MFA, Line, ResumeAction)` per OTP spec. With debugger
/// support present but no debugger registered, OTP's `erts_send_debugger_event`
/// fails and the BIF returns `noproc` (`erl_debugger.c:446`). DREAM matches:
/// this probe registers no debugger, so the delivery has no recipient. (The
/// `ok` path, where the event reaches a live debugger, is covered end-to-end
/// by the `erl_debugger_attach` differential in `dreamvm-interp`.)
#[test]
fn erts_internal_notify_breakpoint_hit_returns_noproc_without_debugger() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("notify-breakpoint-hit");

    compile(
        &erlc,
        &dir,
        "erts_internal_notify_bp_test",
        "-module(erts_internal_notify_bp_test).\n\
         -export([run/0]).\n\
         run() ->\n\
             MFA = {some_mod, some_fun, 0},\n\
             ResumeAction = fun() -> ok end,\n\
             erts_internal:notify_breakpoint_hit(MFA, 1, ResumeAction).\n",
    );

    let value = drive_caller(&dir, "erts_internal_notify_bp_test");
    match &value {
        Term::Atom(a) => assert_eq!(
            a.as_str(),
            "noproc",
            "notify_breakpoint_hit/3 must return noproc with no debugger registered (erl_debugger.c:446)"
        ),
        other => panic!("expected noproc atom, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}
