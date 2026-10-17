//! `erl -noshell`, `-eval`, and `-s`/`-run` boot behaviour, plus BIF probes that run through `-eval`.

mod support;

use predicates::prelude::*;
use support::cli::dreamvm_cli;
#[cfg(unix)]
use support::cli::{collect_ebins_from_root, command_output_with_timeout, mise_otp_root_dir};

/// A node name whose host part the selected domain cannot run under must be
/// refused before the node boots, the way OTP refuses it.
///
/// `net_kernel:create_hostpart/2` answers `{error, short}` for a dotted host
/// under `shortnames`; `create_name/3` logs `Can't set short node name!` and
/// returns `{error, badarg}`, `net_sup` reports `{'EXIT', nodistribution}`, and
/// `clean_halt => true` takes the VM down. Verified against the pinned OTP:
/// `erl -sname n@127.0.0.1 -noshell -eval 'halt(0).'` exits 1 having run no
/// user code, while `erl -sname n@bare`, `erl -name n@bare` and
/// `erl -name n@127.0.0.1` all boot and print their node name.
///
/// DREAM used to boot the refused pair, and what it booted was
/// self-contradictory: `node() = 'n@127.0.0.1'` with
/// `net_kernel:longnames() = false`.
#[test]
fn a_dotted_host_under_short_names_is_refused_like_otp() {
    // The refused pair: dotted host, short domain, explicitly selected.
    dreamvm_cli()
        .args([
            "erl",
            "-sname",
            "n@127.0.0.1",
            "-noshell",
            "-eval",
            "io:format(\"BOOTED ~p~n\", [node()]), halt(0).",
        ])
        .timeout(std::time::Duration::from_secs(60))
        .assert()
        .code(1)
        .stdout(predicate::str::contains("BOOTED").not())
        .stderr(predicate::str::contains("Can't set short node name!"));

    // The three neighbouring shapes OTP accepts must keep booting. A dotless
    // host is valid under BOTH domains, and a dotted host is exactly what the
    // long domain is for -- the refusal is not symmetric.
    //
    // Each name is process-unique because these DO register with EPMD, and a
    // fixed name would collide with a concurrent run in another worktree and
    // fail as `duplicate_name` rather than as the thing under test.
    //
    // A BARE `-name` is deliberately absent: OTP refuses that too when the host
    // has no resolver domain, and DREAM does not reproduce that arm yet. It has
    // a parity-register row rather than an assertion here, so closing it does
    // not have to come back and edit this test.
    let pid = std::process::id();
    for (flag, name) in [
        ("-sname", format!("dream_short_bare_{pid}")),
        ("-name", format!("dream_long_dotless_{pid}@localhost")),
        ("-name", format!("dream_long_dotted_{pid}@127.0.0.1")),
    ] {
        dreamvm_cli()
            .args([
                "erl",
                flag,
                &name,
                "-noshell",
                "-eval",
                "io:format(\"BOOTED ~p~n\", [node()]), halt(0).",
            ])
            .timeout(std::time::Duration::from_secs(60))
            .assert()
            .success()
            .stdout(predicate::str::contains("BOOTED"));
    }
}

// ---------------------------------------------------------------------------
// erl-compat invocation modes: -noshell, -s, -run, -eval (compat-binary tree)
//
// OTP semantics (verified against OTP 29, citing init.erl run_args_to_mfa):
//
// - `-noshell`: suppress the interactive shell. Node still runs.
// - `-s M F A...`: apply M:F([[A1atoms,...]]) during boot (bs2as converter).
//   `-s M F` = M:F([]) (empty atom-list arg); `-s M` = M:start([]).
// - `-run M F A...`: apply M:F(["A1","A2",...]) during boot (bs2ss converter).
//   `-run M F` = M:F() (no args); `-run M` = M:start() (no args).
// - `-eval Expr`: evaluate the Erlang expression string during boot, after the
//   system is up. Dispatched as Apply(erl_eval, eval_str, [ExprBin]); requires
//   erl_eval on the code path (stdlib). Does NOT halt automatically; the expr
//   must call halt() or the node stays up.
//
// The hang regression: `-noshell -eval '..., halt().'` previously warned
// and skipped the -eval, so halt() never ran and the daemon idled until
// SIGTERM. These tests pin the contract: the process must EXIT within a
// bounded timeout.
//
// The tests use `-s init stop` / `-run init stop` since those don't require
// stdlib on the path (init is a preloaded DREAM module). The `-eval` test
// requires mise OTP 29.0.5 for erl_eval on the auto-load path.
// ---------------------------------------------------------------------------

/// `-noshell -s init stop` must exit 0 within a bounded timeout (no hang).
///
/// OTP-confirmed: `erl -noshell -s init stop` exits 0.
/// DREAM: same expected behaviour. The hang was because -s was warned-and-
/// skipped; this test detects regression to that state.
///
/// Does not require OTP stdlib: `init:stop/1` is intercepted in DREAM's
/// interpreter as a preloaded-module BIF.
#[cfg(unix)]
#[test]
fn erl_noshell_s_init_stop_exits_0() {
    use std::os::unix::fs::symlink;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    // Pin DREAM_OTP_ROOT to the disk OTP: this test asserts -s DISPATCH
    // behavior, not embedded-OTP boot speed. The embedded default boots in
    // ~12s (a separately-tracked startup-perf bug), which would trip the 10s
    // dispatch deadline below. The disk path boots in ~1s.
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!("skipping erl_noshell_s_init_stop_exits_0: mise OTP 29.0.5 not installed");
        return;
    };

    let tmp = TempDir::new().expect("create tempdir");
    let erl_path = tmp.path().join("erl");
    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    symlink(&bin, &erl_path).expect("create erl symlink");

    // File-backed capture cannot block boot when its output exceeds a pipe.
    use std::io::{Read, Seek};
    let mut stdout = tempfile::tempfile().expect("stdout capture");
    let mut stderr = tempfile::tempfile().expect("stderr capture");
    let mut child = Command::new(&erl_path)
        .args(["-noshell", "-s", "init", "stop"])
        .env("DREAM_OTP_ROOT", &otp_root)
        .stdout(Stdio::from(
            stdout.try_clone().expect("clone stdout capture"),
        ))
        .stderr(Stdio::from(
            stderr.try_clone().expect("clone stderr capture"),
        ))
        .spawn()
        .expect("spawn erl -noshell -s init stop");

    // Must exit on its own within 10s. A hang means -s was not dispatched.
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(s) = child.try_wait().expect("try_wait") {
            break Some(s);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    // Kill if still running (avoid leaving the child dangling).
    let _ = child.kill();
    let _ = child.wait();
    stdout.rewind().expect("rewind stdout");
    stderr.rewind().expect("rewind stderr");
    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    stdout.read_to_end(&mut stdout_bytes).expect("read stdout");
    stderr.read_to_end(&mut stderr_bytes).expect("read stderr");
    let captured = format!(
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&stdout_bytes),
        String::from_utf8_lossy(&stderr_bytes)
    );

    let status = status.unwrap_or_else(|| {
        panic!("erl_noshell_s_init_stop_exits_0 did not exit within 10s\n{captured}")
    });
    assert!(
        status.success(),
        "`erl -noshell -s init stop` must exit 0, got {status:?}\n{captured}"
    );
}

/// `dreamvm erl -- -noshell -run init stop` must exit 0 within a bounded timeout.
///
/// OTP-confirmed: `erl -noshell -run init stop` exits 0.
/// `-run` uses bs2ss (string args) and calls M:F() for the M-F case.
#[cfg(unix)]
#[test]
fn dream_erl_noshell_run_init_stop_exits_0() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    // Pin DREAM_OTP_ROOT to the disk OTP (see erl_noshell_s_init_stop_exits_0):
    // tests -run dispatch, not embedded boot speed (~12s, tracked separately).
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!(
            "skipping dream_erl_noshell_run_init_stop_exits_0: mise OTP 29.0.5 not installed"
        );
        return;
    };

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    // File-backed capture cannot block boot when its output exceeds a pipe.
    use std::io::{Read, Seek};
    let mut stdout = tempfile::tempfile().expect("stdout capture");
    let mut stderr = tempfile::tempfile().expect("stderr capture");
    let mut child = Command::new(&bin)
        .args(["erl", "--", "-noshell", "-run", "init", "stop"])
        .env("DREAM_OTP_ROOT", &otp_root)
        .stdout(Stdio::from(
            stdout.try_clone().expect("clone stdout capture"),
        ))
        .stderr(Stdio::from(
            stderr.try_clone().expect("clone stderr capture"),
        ))
        .spawn()
        .expect("spawn dreamvm erl -noshell -run init stop");

    // Must exit on its own within 10s.
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(s) = child.try_wait().expect("try_wait") {
            break Some(s);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    let _ = child.kill();
    let _ = child.wait();
    stdout.rewind().expect("rewind stdout");
    stderr.rewind().expect("rewind stderr");
    let mut stdout_bytes = Vec::new();
    let mut stderr_bytes = Vec::new();
    stdout.read_to_end(&mut stdout_bytes).expect("read stdout");
    stderr.read_to_end(&mut stderr_bytes).expect("read stderr");
    let captured = format!(
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&stdout_bytes),
        String::from_utf8_lossy(&stderr_bytes)
    );

    let status = status.unwrap_or_else(|| {
        panic!("dream_erl_noshell_run_init_stop_exits_0 did not exit within 10s\n{captured}")
    });
    assert!(
        status.success(),
        "`dreamvm erl -- -noshell -run init stop` must exit 0, got {status:?}\n{captured}"
    );
}

/// `init:stop/1` badarg from `-eval` must report `init:stop/1` as the top
/// stack frame.
///
/// OTP-confirmed: `catch init:stop(not_integer)` returns
/// `{'EXIT',{badarg,[{init,stop,1,[]} | _]}}`.
#[cfg(unix)]
#[test]
fn dream_erl_eval_init_stop_badarg_reports_init_frame() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!(
            "skip: dream_erl_eval_init_stop_badarg_reports_init_frame requires \
             mise-pinned OTP 29.0.5"
        );
        return;
    };
    let real_erl = otp_root.join("bin/erl");
    if !real_erl.is_file() {
        eprintln!("skip: pinned OTP erl missing at {}", real_erl.display());
        return;
    }

    let expr = r#"io:format("~p~n", [catch init:stop(not_integer)]), halt(0)."#;
    let needle = "{'EXIT',{badarg,[{init,stop,1,[]}";

    let eval_args: Vec<std::ffi::OsString> = vec!["-noshell".into(), "-eval".into(), expr.into()];

    let mut c_erl = std::process::Command::new(&real_erl);
    c_erl.args(&eval_args);
    let c_erl = command_output_with_timeout(
        c_erl,
        std::time::Duration::from_secs(30),
        "C BEAM erl init stop badarg eval",
    );
    assert!(
        c_erl.stdout.contains(needle),
        "C BEAM oracle did not expose the expected top frame. stdout:\n{}",
        c_erl.stdout
    );

    let mut dream_args: Vec<std::ffi::OsString> = vec!["erl".into(), "--".into()];
    dream_args.extend(eval_args);
    for ebin in collect_ebins_from_root(&otp_root) {
        dream_args.push("-pa".into());
        dream_args.push(ebin.as_os_str().to_owned());
    }

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream.args(&dream_args).env("DREAM_LOG", "warn");
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(30),
        "DREAM erl init stop badarg eval",
    );

    assert_eq!(dream.status.code(), c_erl.status.code());
    assert!(
        dream.stdout.contains(needle),
        "expected DREAM stacktrace to expose init:stop/1 first. stdout:\n{}\nstderr:\n{}",
        dream.stdout,
        dream.stderr
    );
    assert!(
        !dream.stdout.contains("{erl_eval,do_eval_str,1"),
        "synthetic init frame should cap the internal eval frame out of the \
         default-depth stacktrace. stdout:\n{}",
        dream.stdout
    );
}

/// `dreamvm erl -- -noshell -eval 'halt().'` must exit 0.
///
/// OTP-confirmed: `erl -noshell -eval 'halt().'` exits 0.
/// Requires mise OTP 29.0.5: erl_eval must be auto-loadable from stdlib.
/// The test skips when OTP is not installed.
#[cfg(unix)]
#[test]
fn dream_erl_noshell_eval_halt_exits_0() {
    // Require mise OTP install for erl_eval.
    let home = std::env::var_os("HOME").expect("HOME must be set");
    let otp_root = std::path::Path::new(&home).join(".local/share/mise/installs/erlang/29.0.5");
    if !otp_root.is_dir() {
        eprintln!(
            "skip: dream_erl_noshell_eval_halt_exits_0 requires mise-pinned OTP 29.0.5 \
             (run `mise install` to provision it)"
        );
        return;
    }

    // Collect stdlib ebin dirs so erl_eval can be auto-loaded.
    let ebins: Vec<std::path::PathBuf> = std::fs::read_dir(otp_root.join("lib"))
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("ebin"))
        .filter(|p| p.is_dir())
        .collect();

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    // Build the args: `dreamvm erl -- -noshell -eval 'halt().' -pa <each ebin>`
    let mut args: Vec<std::ffi::OsString> = vec![
        "erl".into(),
        "--".into(),
        "-noshell".into(),
        "-eval".into(),
        "halt().".into(),
    ];
    for ebin in &ebins {
        args.push("-pa".into());
        args.push(ebin.as_os_str().to_owned());
    }

    let mut child = Command::new(&bin)
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn dreamvm erl -noshell -eval halt()");

    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(s) = child.try_wait().expect("try_wait") {
            break Some(s);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    let _ = child.kill();
    let _ = child.wait();

    let status = status.expect(
        "`dreamvm erl -- -noshell -eval 'halt().'` did not exit within 30s \
         (hang detected -- -eval was likely warned-and-skipped)",
    );
    assert!(
        status.success(),
        "`dreamvm erl -- -noshell -eval 'halt().'` must exit 0, got {status:?}"
    );
}

/// `-eval` must preserve Erlang string literals exactly as the user's argv
/// supplied them. The argv-to-vm.args bridge used to treat embedded double
/// quotes as vm.args quoting syntax and stripped them before `erl_eval` saw the
/// expression.
#[cfg(unix)]
#[test]
fn dream_erl_eval_preserves_string_literals() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!("skip: dream_erl_eval_preserves_string_literals requires mise-pinned OTP 29.0.5");
        return;
    };
    let real_erl = otp_root.join("bin/erl");
    if !real_erl.is_file() {
        eprintln!("skip: pinned OTP erl missing at {}", real_erl.display());
        return;
    }

    let expr = r#"io:format("ok~n"), halt()."#;
    let mut eval_args: Vec<std::ffi::OsString> =
        vec!["-noshell".into(), "-eval".into(), expr.into()];
    for ebin in collect_ebins_from_root(&otp_root) {
        eval_args.push("-pa".into());
        eval_args.push(ebin.as_os_str().to_owned());
    }

    let mut c_erl = std::process::Command::new(&real_erl);
    c_erl.args(&eval_args);
    let c_erl = command_output_with_timeout(
        c_erl,
        std::time::Duration::from_secs(30),
        "C BEAM erl string-literal eval",
    );

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream.arg("erl").arg("--").args(&eval_args);
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(30),
        "DREAM erl string-literal eval",
    );

    assert_eq!(dream.status.code(), c_erl.status.code());
    assert_eq!(dream.stdout, c_erl.stdout);
    assert_eq!(dream.stderr, c_erl.stderr);
    assert_eq!(dream.stdout, "ok\n");
}

/// `-eval Expr` must accept an expression sequence with NO trailing period,
/// matching OTP. `erl -noshell -eval 'io:format("ok~n"), halt(0)'` (note: no
/// `.` after `halt(0)`) prints `ok` and exits 0 on C BEAM.
///
/// OTP's `init:start_it({eval,Bin})` scans the expression and appends a `dot`
/// token when the token stream does not already end in one (init.erl
/// `start_it/1`), so a complete-form terminator is optional. DREAM dispatched
/// `-eval` straight through `erl_eval:eval_str/1`, which requires the form to
/// already terminate in a dot and otherwise raises `*** Incomplete form
/// (missing .<cr>?)`. This pins the OTP-faithful optional-terminator contract.
#[cfg(unix)]
#[test]
fn dream_erl_eval_without_trailing_period_matches_c_beam() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!(
            "skip: dream_erl_eval_without_trailing_period_matches_c_beam requires \
             mise-pinned OTP 29.0.5"
        );
        return;
    };
    let real_erl = otp_root.join("bin/erl");
    if !real_erl.is_file() {
        eprintln!("skip: pinned OTP erl missing at {}", real_erl.display());
        return;
    }

    // No `.` after `halt(0)`: a period-less expression sequence.
    let expr = r#"io:format("ok~n"), halt(0)"#;
    let mut eval_args: Vec<std::ffi::OsString> =
        vec!["-noshell".into(), "-eval".into(), expr.into()];
    for ebin in collect_ebins_from_root(&otp_root) {
        eval_args.push("-pa".into());
        eval_args.push(ebin.as_os_str().to_owned());
    }

    let mut c_erl = std::process::Command::new(&real_erl);
    c_erl.args(&eval_args);
    let c_erl = command_output_with_timeout(
        c_erl,
        std::time::Duration::from_secs(30),
        "C BEAM erl period-less eval",
    );

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream.arg("erl").arg("--").args(&eval_args);
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(30),
        "DREAM erl period-less eval",
    );

    assert_eq!(
        c_erl.stdout, "ok\n",
        "C BEAM oracle for the period-less expr should print `ok`"
    );
    assert_eq!(
        dream.status.code(),
        c_erl.status.code(),
        "exit code differs from C BEAM. DREAM stderr:\n{}",
        dream.stderr
    );
    assert_eq!(
        dream.stdout, c_erl.stdout,
        "period-less `-eval` must evaluate (no `*** Incomplete form`). \
         DREAM stdout:\n{}\nstderr:\n{}",
        dream.stdout, dream.stderr
    );
}

/// Boot-tail fidelity: a stacktrace captured by a `-noshell -eval` expression
/// bottoms out in OTP's preloaded `init` boot chain -- `{init,start_it,1,[]}`,
/// `{init,start_em,1,[]}`, `{init,do_boot,3,[]}` -- NOT in DREAM's internal
/// boot driver.
///
/// OTP's `init:start_it({eval,Bin})` scans/parses the expression and calls
/// `erl_eval:exprs/6` directly, so a trace bottoms out
/// `{erl_eval,exprs,6,_}` then the three `init` frames. DREAM walks the boot
/// script through `dreamvm_boot_driver` and evaluates the `-eval` string via
/// `erl_eval:do_eval_str/1`, so an untreated trace leaked
/// `{erl_eval,do_eval_str,1,_}`, `{dreamvm_boot_driver,handle_apply,3,_}`,
/// `{dreamvm_boot_driver,eval_script,1,_}` instead. The stacktrace-materialiser
/// drops the DREAM-only `do_eval_str` helper frame and substitutes the `init`
/// tail (`erts/preloaded/src/init.erl`), so the FULL caught trace -- captured
/// here by `catch erlang:error(boom)` and printed with `~p` -- must be
/// byte-identical to C BEAM's. Because DREAM runs OTP's own `erl_eval.beam`,
/// the user-level frames above the tail already match; this pins the boot tail.
#[cfg(unix)]
#[test]
fn dream_erl_eval_boot_tail_stacktrace_matches_c_beam() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!(
            "skip: dream_erl_eval_boot_tail_stacktrace_matches_c_beam requires \
             mise-pinned OTP 29.0.5"
        );
        return;
    };
    let real_erl = otp_root.join("bin/erl");
    if !real_erl.is_file() {
        eprintln!("skip: pinned OTP erl missing at {}", real_erl.display());
        return;
    }

    // `catch erlang:error(boom)` yields `{'EXIT', {boom, Stacktrace}}`; print
    // the whole term so the boot tail (init chain, empty `Loc`) is in the diff.
    let expr = r#"X = (catch erlang:error(boom)), io:format("~p~n", [X]), halt(0)"#;
    let mut eval_args: Vec<std::ffi::OsString> =
        vec!["-noshell".into(), "-eval".into(), expr.into()];
    for ebin in collect_ebins_from_root(&otp_root) {
        eval_args.push("-pa".into());
        eval_args.push(ebin.as_os_str().to_owned());
    }

    let mut c_erl = std::process::Command::new(&real_erl);
    c_erl.args(&eval_args);
    let c_erl = command_output_with_timeout(
        c_erl,
        std::time::Duration::from_secs(30),
        "C BEAM erl boot-tail eval",
    );

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream.arg("erl").arg("--").args(&eval_args);
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(30),
        "DREAM erl boot-tail eval",
    );

    assert!(
        c_erl.stdout.contains("{init,start_it,1,[]}"),
        "C BEAM oracle should show the init boot tail; got:\n{}",
        c_erl.stdout
    );
    assert_eq!(
        dream.status.code(),
        c_erl.status.code(),
        "exit code differs from C BEAM. DREAM stderr:\n{}",
        dream.stderr
    );
    assert_eq!(
        dream.stdout, c_erl.stdout,
        "`-eval` caught-stacktrace boot tail must match C BEAM (init chain, no \
         dreamvm_boot_driver / erl_eval:do_eval_str leak). DREAM stdout:\n{}\nstderr:\n{}",
        dream.stdout, dream.stderr
    );
}

/// `lists:foldl/3` (and any module fn whose name+arity collides with an ETS
/// BIF) evaluated via the shell / `-eval` path must NOT be mis-dispatched into
/// the ETS table. `erl_eval` lowers `lists:foldl(Fun, Acc, List)` to
/// `apply(lists, foldl, [Fun, Acc, List])`; the `apply/3` interceptor looked up
/// the ETS BIF table by `(function, arity)` WITHOUT first confirming the module
/// was `ets`, so `foldl/3` collided with `ets:foldl/3` (HO registry) and was
/// dispatched through the non-HO ETS table as `ets:new` -- a VM panic
/// (`shim_new_2` asserts 2 args, got 3). This pins the OTP result and, more
/// importantly, that the VM does not crash.
#[cfg(unix)]
#[test]
fn dream_erl_eval_lists_foldl_does_not_collide_with_ets_bif() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!(
            "skip: dream_erl_eval_lists_foldl_does_not_collide_with_ets_bif requires \
             mise-pinned OTP 29.0.5"
        );
        return;
    };
    let real_erl = otp_root.join("bin/erl");
    if !real_erl.is_file() {
        eprintln!("skip: pinned OTP erl missing at {}", real_erl.display());
        return;
    }

    // foldl AND foldr both collide with the ETS HO BIFs of the same name/arity.
    let expr = r#"io:format("~p ~p~n", [lists:foldl(fun(X,A)->X+A end,0,lists:seq(1,10)), lists:foldr(fun(X,A)->[X|A] end,[],[1,2,3])]), halt(0)"#;
    let mut eval_args: Vec<std::ffi::OsString> =
        vec!["-noshell".into(), "-eval".into(), expr.into()];
    for ebin in collect_ebins_from_root(&otp_root) {
        eval_args.push("-pa".into());
        eval_args.push(ebin.as_os_str().to_owned());
    }

    let mut c_erl = std::process::Command::new(&real_erl);
    c_erl.args(&eval_args);
    let c_erl = command_output_with_timeout(
        c_erl,
        std::time::Duration::from_secs(30),
        "C BEAM erl foldl/ets collision",
    );

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream.arg("erl").arg("--").args(&eval_args);
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(30),
        "DREAM erl foldl/ets collision",
    );

    assert_eq!(
        c_erl.stdout, "55 [1,2,3]\n",
        "C BEAM oracle for the foldl/foldr expr"
    );
    assert!(
        !dream.stderr.contains("PANIC"),
        "lists:foldl via apply/3 must not panic the VM. DREAM stderr:\n{}",
        dream.stderr
    );
    assert_eq!(
        dream.status.code(),
        c_erl.status.code(),
        "exit code differs from C BEAM. DREAM stderr:\n{}",
        dream.stderr
    );
    assert_eq!(
        dream.stdout, c_erl.stdout,
        "lists:foldl/foldr via apply/3 must match C BEAM, not the ETS table. \
         DREAM stdout:\n{}\nstderr:\n{}",
        dream.stdout, dream.stderr
    );
}

/// The `!` send operator must work in interpreted (`erl_eval` / shell / `-eval`)
/// code. `erl_eval` evaluates `A ! B` by applying `erlang:'!'/2`
/// (`erl_eval.erl::eval_op/7` -> `do_apply(erlang, '!', [A, B])`), so the
/// function form of the operator must be a registered BIF. DREAM only
/// registered `erlang:send/2` (used for `Instruction::Send` in compiled code),
/// so every interpreted `A ! B` raised `*** eval failed: undefined` -- breaking
/// shell / `-eval` message passing and any spawned `fun () -> Pid ! Msg end`
/// (the spawned fun crashed on `!`, so the message never arrived and the
/// receiver deadlocked).
#[cfg(unix)]
#[test]
fn dream_erl_eval_bang_operator_sends_and_receives() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!(
            "skip: dream_erl_eval_bang_operator_sends_and_receives requires \
             mise-pinned OTP 29.0.5"
        );
        return;
    };
    let real_erl = otp_root.join("bin/erl");
    if !real_erl.is_file() {
        eprintln!("skip: pinned OTP erl missing at {}", real_erl.display());
        return;
    }

    // A spawned fun sends `pong` back via the `!` operator; the eval process
    // receives it. Exercises `!` both in the spawned interpreted fun and the
    // (implicit) self-targeted delivery, plus the interpreted `receive`.
    let expr = r#"Self = self(), spawn(fun() -> Self ! pong end), receive M -> io:format("~p~n", [M]) end, halt(0)"#;
    let mut eval_args: Vec<std::ffi::OsString> =
        vec!["-noshell".into(), "-eval".into(), expr.into()];
    for ebin in collect_ebins_from_root(&otp_root) {
        eval_args.push("-pa".into());
        eval_args.push(ebin.as_os_str().to_owned());
    }

    let mut c_erl = std::process::Command::new(&real_erl);
    c_erl.args(&eval_args);
    let c_erl = command_output_with_timeout(
        c_erl,
        std::time::Duration::from_secs(30),
        "C BEAM erl bang-operator send/receive",
    );

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream.arg("erl").arg("--").args(&eval_args);
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(30),
        "DREAM erl bang-operator send/receive",
    );

    assert_eq!(
        c_erl.stdout, "pong\n",
        "C BEAM oracle: the spawned fun's `Self ! pong` must be received"
    );
    assert!(
        !dream.stderr.contains("eval failed: undefined"),
        "the `!` operator must be a registered BIF (erlang:'!'/2). \
         DREAM stderr:\n{}",
        dream.stderr
    );
    assert_eq!(
        dream.stdout, c_erl.stdout,
        "interpreted `A ! B` must send + be received like C BEAM. \
         DREAM stdout:\n{}\nstderr:\n{}",
        dream.stdout, dream.stderr
    );
}

/// `spawn(M, F, A)` of a module that is NOT yet loaded (but present on the code
/// path) must autoload `M` and run the child -- matching OTP, where the child
/// runs `erts_internal:spawn_init({M,F,A})` -> `apply(M, F, A)`, and an unloaded
/// `M` triggers `error_handler:undefined_function/3` -> `code:ensure_loaded(M)`
/// before the call. DREAM resolves the spawn entry IP eagerly in
/// `drain_spawn_intents`, which only consulted already-loaded modules, so the
/// child was created then died `undef`. The bug bit the shell / `-eval` case
/// (the spawned module was never referenced, so never lazily loaded), but was
/// general (a compiled `spawn` of an unloaded module failed too).
#[cfg(unix)]
#[test]
fn dream_erl_eval_spawn3_autoloads_unloaded_module() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!(
            "skip: dream_erl_eval_spawn3_autoloads_unloaded_module requires \
             mise-pinned OTP 29.0.5"
        );
        return;
    };
    let real_erl = otp_root.join("bin/erl");
    let real_erlc = otp_root.join("bin/erlc");
    if !real_erl.is_file() || !real_erlc.is_file() {
        eprintln!(
            "skip: pinned OTP erl/erlc missing under {}",
            otp_root.display()
        );
        return;
    }

    // A tiny module whose `relay/2` sends a message back. It is NEVER called
    // directly in the expression below -- only used as a `spawn/3` target -- so
    // it is not loaded until the spawn autoloads it.
    let scratch = tempfile::TempDir::new().unwrap();
    std::fs::write(
        scratch.path().join("relaymod.erl"),
        b"-module(relaymod).\n-export([relay/2]).\nrelay(P, M) -> P ! M.\n",
    )
    .unwrap();
    let compile = std::process::Command::new(&real_erlc)
        .arg("relaymod.erl")
        .current_dir(scratch.path())
        .output()
        .expect("compile relaymod.erl");
    assert!(
        compile.status.success() && scratch.path().join("relaymod.beam").is_file(),
        "failed to compile relaymod fixture: {}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let expr = r#"spawn(relaymod, relay, [self(), hi]), receive M -> io:format("~p~n", [M]) after 2000 -> io:format("timedout~n") end, halt(0)"#;
    let mut eval_args: Vec<std::ffi::OsString> = vec![
        "-noshell".into(),
        "-pa".into(),
        scratch.path().as_os_str().to_owned(),
        "-eval".into(),
        expr.into(),
    ];
    for ebin in collect_ebins_from_root(&otp_root) {
        eval_args.push("-pa".into());
        eval_args.push(ebin.as_os_str().to_owned());
    }

    let mut c_erl = std::process::Command::new(&real_erl);
    c_erl.args(&eval_args);
    let c_erl = command_output_with_timeout(
        c_erl,
        std::time::Duration::from_secs(30),
        "C BEAM erl spawn/3 autoload",
    );

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream.arg("erl").arg("--").args(&eval_args);
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(30),
        "DREAM erl spawn/3 autoload",
    );

    assert_eq!(
        c_erl.stdout, "hi\n",
        "C BEAM oracle: the autoloaded spawn child must relay `hi`"
    );
    assert_eq!(
        dream.stdout, c_erl.stdout,
        "spawn(M,F,A) of an unloaded module must autoload + run the child. \
         DREAM stdout:\n{}\nstderr:\n{}",
        dream.stdout, dream.stderr
    );
}

/// `monitor/3` with the OTP 24+ `{tag, T}` option must deliver the DOWN message
/// with `T` as its first element (`{T, Ref, process, Pid, Reason}`) instead of
/// the default `'DOWN'` atom. A bare `monitor/2` still uses `'DOWN'`. This pins
/// `element(1)` of the DOWN (the ref/pid identity terms differ across VMs, so the
/// tag element is the stable contract).
#[cfg(unix)]
#[test]
fn dream_monitor_custom_tag_drives_down_first_element() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!(
            "skip: dream_monitor_custom_tag_drives_down_first_element requires mise OTP 29.0.5"
        );
        return;
    };
    let real_erl = otp_root.join("bin/erl");
    if !real_erl.is_file() {
        eprintln!("skip: pinned OTP erl missing at {}", real_erl.display());
        return;
    }

    // Three cases on one line: custom atom tag, custom tuple tag, and the
    // default (no tag) -> 'DOWN'. Print the first element of each DOWN.
    let expr = r#"F = fun(Opts) -> P = spawn(fun() -> ok end), _ = monitor(process, P, Opts), receive M -> element(1, M) after 1000 -> timeout end end, G = fun() -> P = spawn(fun() -> ok end), _ = monitor(process, P), receive M -> element(1, M) after 1000 -> timeout end end, io:format("~p ~p ~p~n", [F([{tag, my_tag}]), F([{tag, {c, 1}}]), G()]), halt(0)"#;
    let mut eval_args: Vec<std::ffi::OsString> =
        vec!["-noshell".into(), "-eval".into(), expr.into()];
    for ebin in collect_ebins_from_root(&otp_root) {
        eval_args.push("-pa".into());
        eval_args.push(ebin.as_os_str().to_owned());
    }

    let mut c_erl = std::process::Command::new(&real_erl);
    c_erl.args(&eval_args);
    let c_erl = command_output_with_timeout(
        c_erl,
        std::time::Duration::from_secs(30),
        "C BEAM monitor custom tag",
    );

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream.arg("erl").arg("--").args(&eval_args);
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(30),
        "DREAM monitor custom tag",
    );

    assert_eq!(
        c_erl.stdout, "my_tag {c,1} 'DOWN'\n",
        "C BEAM oracle: custom tags drive the DOWN first element; bare monitor uses 'DOWN'"
    );
    assert_eq!(
        dream.stdout, c_erl.stdout,
        "monitor/3 {{tag, T}} must drive the DOWN first element. \
         DREAM stdout:\n{}\nstderr:\n{}",
        dream.stdout, dream.stderr
    );
}

/// An ETS table's heir `Data` (`ets:new(_, [{heir, Pid, Data}])`) is retained
/// in the table config and read into the `{'ETS-TRANSFER', Tid, From, Data}`
/// message on owner exit. It must be retained as an owned graph, not stored via a
/// borrow of the caller's resident storage: collection or owner exit must not
/// invalidate the retained data. This drives the full path: an owner spawns, sets a fresh-list
/// heir Data, GCs (reclaiming the un-detached cells), then exits; the heir must
/// receive the Data intact.
#[cfg(unix)]
#[test]
fn dream_ets_heir_data_survives_owner_gc_and_exit() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!("skip: dream_ets_heir_data_survives_owner_gc_and_exit requires mise OTP 29.0.5");
        return;
    };
    let real_erl = otp_root.join("bin/erl");
    if !real_erl.is_file() {
        eprintln!("skip: pinned OTP erl missing at {}", real_erl.display());
        return;
    }

    let expr = r#"Parent = self(), Owner = spawn(fun () -> _T = ets:new(t, [public, {heir, Parent, lists:seq(1, 500)}]), erlang:garbage_collect(), Parent ! ready, receive die -> ok end end), receive ready -> ok end, Owner ! die, receive {'ETS-TRANSFER', _Tid, Owner, Data} -> io:format("~p~n", [lists:sum(Data)]) after 3000 -> io:format("timeout~n") end, halt(0)"#;
    let mut eval_args: Vec<std::ffi::OsString> =
        vec!["-noshell".into(), "-eval".into(), expr.into()];
    for ebin in collect_ebins_from_root(&otp_root) {
        eval_args.push("-pa".into());
        eval_args.push(ebin.as_os_str().to_owned());
    }

    let mut c_erl = std::process::Command::new(&real_erl);
    c_erl.args(&eval_args);
    let c_erl = command_output_with_timeout(
        c_erl,
        std::time::Duration::from_secs(30),
        "C BEAM ets heir transfer",
    );

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream.arg("erl").arg("--").args(&eval_args);
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(30),
        "DREAM ets heir transfer",
    );

    assert_eq!(
        c_erl.stdout, "125250\n",
        "C BEAM oracle: heir receives the intact 1..500 list (sum 125250)"
    );
    assert!(
        dream.status.success(),
        "ETS heir transfer after owner GC+exit must not crash (owned graph capture). \
         DREAM exit {:?} stderr:\n{}",
        dream.status.code(),
        dream.stderr
    );
    assert_eq!(
        dream.stdout, c_erl.stdout,
        "the heir Data must survive the owner's GC + exit intact. \
         DREAM stdout:\n{}\nstderr:\n{}",
        dream.stdout, dream.stderr
    );
}

/// `ets:update_element` (and `update_counter`/`select_replace`) must store the
/// new value into the table-owned graph. The retained row must remain valid
/// after collection of the updating process, without borrowing its resident
/// storage. This pins the scenario: update a row to a freshly-built list, force
/// the caller's GC, churn the heap to reuse the freed cells, then read it back.
#[cfg(unix)]
#[test]
fn dream_ets_update_element_survives_caller_gc() {
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!("skip: dream_ets_update_element_survives_caller_gc requires mise OTP 29.0.5");
        return;
    };
    let real_erl = otp_root.join("bin/erl");
    if !real_erl.is_file() {
        eprintln!("skip: pinned OTP erl missing at {}", real_erl.display());
        return;
    }

    // Insert a row, update_element its 2nd field to a fresh 1..500 list, GC the
    // caller (reclaiming the young arena the new list was built in), churn the
    // heap to overwrite any freed cells, then sum the stored list back. A
    // shared (un-detached) store dangles after the GC -> wrong sum or a crash.
    let expr = r#"T = ets:new(t, [set]), ets:insert(T, {k, placeholder}), ets:update_element(T, k, {2, lists:seq(1, 500)}), erlang:garbage_collect(), _ = [lists:seq(1, 100) || _ <- lists:seq(1, 50)], erlang:garbage_collect(), [{k, V}] = ets:lookup(T, k), io:format("~p~n", [lists:sum(V)]), halt(0)"#;
    let mut eval_args: Vec<std::ffi::OsString> =
        vec!["-noshell".into(), "-eval".into(), expr.into()];
    for ebin in collect_ebins_from_root(&otp_root) {
        eval_args.push("-pa".into());
        eval_args.push(ebin.as_os_str().to_owned());
    }

    let mut c_erl = std::process::Command::new(&real_erl);
    c_erl.args(&eval_args);
    let c_erl = command_output_with_timeout(
        c_erl,
        std::time::Duration::from_secs(30),
        "C BEAM ets:update_element + gc",
    );

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut dream = std::process::Command::new(&bin);
    dream.arg("erl").arg("--").args(&eval_args);
    let dream = command_output_with_timeout(
        dream,
        std::time::Duration::from_secs(30),
        "DREAM ets:update_element + gc",
    );

    assert_eq!(c_erl.stdout, "125250\n", "C BEAM oracle: sum(1..500)");
    assert!(
        dream.status.success(),
        "ets:update_element + caller GC must not crash the VM (owned graph capture). \
         DREAM exit {:?} stderr:\n{}",
        dream.status.code(),
        dream.stderr
    );
    assert_eq!(
        dream.stdout, c_erl.stdout,
        "the ETS-stored list must survive the caller's GC intact. \
         DREAM stdout:\n{}\nstderr:\n{}",
        dream.stdout, dream.stderr
    );
}

// ---------------------------------------------------------------------------
// -args_file expansion: inline command-line and nested chaining
//
// OTP semantics (verified against OTP 29, citing erlexec.c::initial_argv_massage
// and erlexec.c::read_args_file):
//
// - A command-line `-args_file <path>` token is expanded *before* any flag
//   interpretation: the file's flags are spliced at the token's position.
//   A `-noshell` inside the file therefore suppresses the interactive shell
//   just as if it appeared directly on the command line.
//
// - Nested `-args_file` inside the referenced file is followed recursively
//   (erlexec.c::read_args_file calls itself on each `-args_file` it finds).
//
// - The `-args_file <path>` pair itself is consumed by erlexec and does NOT
//   appear in `init:get_argument/1` (verified: OTP returns `error` for
//   `init:get_argument(args_file)`).
//
// The tests use `-s init stop` (no stdlib required) as the action so the
// process exits on its own within a bounded timeout -- a hang means the
// `-noshell` was invisible and the daemon booted an interactive shell that
// blocks indefinitely.
// ---------------------------------------------------------------------------

/// A `-noshell` inside a command-line `-args_file` file must suppress the
/// interactive shell. The combined effect (`-args_file <file>  -s init stop`)
/// must exit 0 within a bounded timeout.
///
/// OTP reference: `erlexec.c::initial_argv_massage` -- the command-line
/// `-args_file` token is replaced by the file's flags before any other
/// processing, so a `-noshell` in the file is as effective as one on the
/// command line itself.
///
/// This is the end-to-end regression pin for the gap surfaced in the
/// 2026-06-11 erl-shim review: before the fix, `-args_file` was recorded
/// as an inert init flag and the `-noshell` inside the file was invisible.
#[cfg(unix)]
#[test]
fn dream_erl_args_file_noshell_in_file_suppresses_shell_and_exits_0() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    // Pin DREAM_OTP_ROOT to the disk OTP (see erl_noshell_s_init_stop_exits_0):
    // tests -args_file -noshell visibility + dispatch, not embedded boot speed
    // (~12s, tracked separately) which would trip the 10s deadline.
    let Some(otp_root) = mise_otp_root_dir() else {
        eprintln!(
            "skipping dream_erl_args_file_noshell_in_file_suppresses_shell_and_exits_0: \
             mise OTP 29.0.5 not installed"
        );
        return;
    };

    let tmp = TempDir::new().expect("create tempdir");
    let args_file = tmp.path().join("suppress.args");
    // The file contains -noshell; the test adds -s init stop on the command line.
    std::fs::write(&args_file, "-noshell\n").expect("write args_file");

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut child = Command::new(&bin)
        .args([
            "erl",
            "--",
            "-args_file",
            args_file.to_str().unwrap(),
            "-s",
            "init",
            "stop",
        ])
        .env("DREAM_OTP_ROOT", &otp_root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn dreamvm erl -- -args_file <noshell> -s init stop");

    // Must exit on its own within 10s. A hang means -noshell inside the
    // args_file was invisible (shell was started, which blocks indefinitely).
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(s) = child.try_wait().expect("try_wait") {
            break Some(s);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    let _ = child.kill();
    let _ = child.wait();

    let status = status.expect(
        "`dreamvm erl -- -args_file <noshell> -s init stop` did not exit within 10s \
         (hang detected -- -noshell in the args_file was likely invisible)",
    );
    assert!(
        status.success(),
        "`dreamvm erl -- -args_file <noshell> -s init stop` must exit 0, got {status:?}"
    );
}

/// A nested `-args_file` inside the first `-args_file` is followed recursively.
/// The action (`-s init stop`) lives in the nested file; the outer file only
/// chains to it. The whole invocation must exit 0 within a bounded timeout.
///
/// OTP reference: `erlexec.c::read_args_file` calls itself when it finds a
/// `-args_file` directive, so nesting is arbitrarily deep (bounded here to
/// two levels: command-line -> outer.args -> inner.args).
#[cfg(unix)]
#[test]
fn dream_erl_nested_args_file_is_followed_and_exits_0() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    let tmp = TempDir::new().expect("create tempdir");
    let inner = tmp.path().join("inner.args");
    let outer = tmp.path().join("outer.args");
    // The innermost file carries -noshell and the stop action.
    std::fs::write(&inner, "-noshell\n-s init stop\n").expect("write inner.args");
    // The outer file only chains to the inner.
    std::fs::write(&outer, format!("-args_file {}\n", inner.to_str().unwrap()))
        .expect("write outer.args");

    let bin = assert_cmd::cargo::cargo_bin("dreamvm");
    let mut child = Command::new(&bin)
        .args(["erl", "--", "-args_file", outer.to_str().unwrap()])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn dreamvm erl -- -args_file outer (nested chain)");

    // Must exit on its own within 10s.
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(s) = child.try_wait().expect("try_wait") {
            break Some(s);
        }
        if Instant::now() > deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    let _ = child.kill();
    let _ = child.wait();

    let status = status.expect(
        "`dreamvm erl -- -args_file outer` (nested chain) did not exit within 10s \
         (hang detected -- nested -args_file chaining was not followed)",
    );
    assert!(
        status.success(),
        "`dreamvm erl -- -args_file outer` (nested chain) must exit 0, got {status:?}"
    );
}
