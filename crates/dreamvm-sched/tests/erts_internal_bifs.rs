//! Real BEAM coverage of ordinary internal purge refusal and debugger wrappers.
//!
//! OTP restricts `purge_module/2` to its privileged code-purger process before
//! validating either argument (`beam_bif_load.c::erts_internal_purge_module_2`).
//! These ordinary callers therefore observe `notsup`. Debugger scenarios enable
//! the actual VM debugger flag and execute the pinned breakpoint wrapper.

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
fn drive_caller(dir: &Path, caller: &str, debugger_enabled: bool) -> Term {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut sched = Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
    sched.vm_registries().set_debugger_enabled(debugger_enabled);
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

/// Ordinary callers cannot enter any privileged purge operation.
#[test]
fn erts_internal_purge_module_refuses_ordinary_operations() {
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
             {refused(prepare), refused(prepare_on_load),\n\
              refused(abort), refused(complete)}.\n\
         refused(Op) ->\n\
             try erts_internal:purge_module(some_module, Op) of\n\
                 V -> {unexpected, V}\n\
             catch error:notsup -> caught_notsup end.\n",
    );

    let value = drive_caller(&dir, "erts_internal_purge_test", false);

    let Term::Tuple(elems) = &value else {
        panic!("expected 4-tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 4, "expected 4 elements, got {value:?}");

    let atom_str = |t: &Term| match t {
        Term::Atom(a) => a.as_str().to_owned(),
        other => panic!("expected atom, got {other:?}"),
    };

    for value in elems {
        assert_eq!(
            atom_str(value),
            "caught_notsup",
            "ordinary purge is privileged"
        );
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erts_internal:purge_module/2` rejects an ordinary caller before checking an unknown Op atom.
#[test]
fn erts_internal_purge_module_unknown_op_still_raises_notsup() {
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
                 error:notsup -> caught_notsup\n\
             end.\n",
    );

    let value = drive_caller(&dir, "erts_internal_purge_bad_op", false);
    match &value {
        Term::Atom(a) => assert_eq!(
            a.as_str(),
            "caught_notsup",
            "ordinary caller must raise notsup before Op validation"
        ),
        other => panic!("expected caught_notsup atom, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

/// `erts_internal:purge_module/2` rejects an ordinary caller before checking its module argument.
#[test]
fn erts_internal_purge_module_non_atom_module_still_raises_notsup() {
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
                 error:notsup -> caught_notsup\n\
             end.\n",
    );

    let value = drive_caller(&dir, "erts_internal_purge_bad_mod", false);
    match &value {
        Term::Atom(a) => assert_eq!(
            a.as_str(),
            "caught_notsup",
            "ordinary caller must raise notsup before module validation"
        ),
        other => panic!("expected caught_notsup atom, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// erts_internal:breakpoint/4  +  erts_internal:notify_breakpoint_hit/3
// ---------------------------------------------------------------------------
//
// OTP's breakpoint wrapper calls notify and returns ok when no debugger is
// registered. Enable debugger support first, as the default VM rejects notify
// with undef (`erl_debugger.c::BIF_UNDEF_IF_NO_DEBUGGER_SUPPORT`).

/// The actual breakpoint wrapper returns ok after notify reports noproc.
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

    let value = drive_caller(&dir, "erts_internal_breakpoint_test", true);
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

    let value = drive_caller(&dir, "erts_internal_notify_bp_test", true);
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

/// `erts_internal:trace_info(Session, system, all)` and `erlang:trace_info(system, all)`
/// return `{system, [Options]}` and enforce OTP cause parity.
#[test]
fn erts_internal_trace_info_system_all_and_error_causes() {
    let Some(erlc) = erlc_path() else {
        eprintln!("skipping: mise OTP 29.0.5 not installed");
        return;
    };
    let dir = unique_tmpdir("trace-info-system");

    compile(
        &erlc,
        &dir,
        "erts_internal_trace_info_test",
        "-module(erts_internal_trace_info_test).\n\
         -export([run/0]).\n\
         run() ->\n\
             Legacy = erts_internal:trace_info(legacy, system, all),\n\
             LegacyPub = erlang:trace_info(system, all),\n\
             Sess = erts_internal:trace_session_create(info_sess, self(), []),\n\
             Scoped = erts_internal:trace_info(Sess, system, all),\n\
             true = erts_internal:trace_session_destroy(Sess),\n\
             BadSess = try erts_internal:trace_info(invalid_session, system, all) catch error:badarg -> caught_sess end,\n\
             BadTarget = try erts_internal:trace_info(legacy, invalid_target, all) catch error:badarg -> caught_target end,\n\
             BadItem = try erts_internal:trace_info(legacy, system, invalid_item) catch error:badarg -> caught_item end,\n\
             {Legacy, LegacyPub, Scoped, BadSess, BadTarget, BadItem}.\n",
    );

    let value = drive_caller(&dir, "erts_internal_trace_info_test", false);
    let Term::Tuple(elems) = &value else {
        panic!("expected tuple, got {value:?}");
    };
    assert_eq!(elems.len(), 6);
    let Term::Tuple(legacy) = &elems[0] else {
        panic!("expected tuple for Legacy");
    };
    assert!(matches!(&legacy[0], Term::Atom(a) if a.as_str() == "system"));
    let Term::Tuple(pub_res) = &elems[1] else {
        panic!("expected tuple for LegacyPub");
    };
    assert!(matches!(&pub_res[0], Term::Atom(a) if a.as_str() == "system"));
    let Term::Tuple(scoped) = &elems[2] else {
        panic!("expected tuple for Scoped");
    };
    assert!(matches!(&scoped[0], Term::Atom(a) if a.as_str() == "system"));
    assert!(matches!(&elems[3], Term::Atom(a) if a.as_str() == "caught_sess"));
    assert!(matches!(&elems[4], Term::Atom(a) if a.as_str() == "caught_target"));
    assert!(matches!(&elems[5], Term::Atom(a) if a.as_str() == "caught_item"));

    let _ = std::fs::remove_dir_all(&dir);
}
