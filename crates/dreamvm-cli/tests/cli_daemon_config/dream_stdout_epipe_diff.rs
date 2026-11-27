//! Differential: standard output whose reader has gone away, DREAM vs the
//! pinned OTP.
//!
//! OTP's `prim_tty:writer_loop/2` (`lib/kernel/src/prim_tty.erl`) exits with
//! the reason a synchronous `write_nif/2` returns, here `epipe` from a failed
//! `writev` (`erts/emulator/nifs/common/prim_tty_nif.c`, `tty_write_nif`;
//! `SIGPIPE` is ignored by `sys_drivers.c`). `user_drv` logs
//! `Writer crashed (epipe)` and stops (`server(info, {'EXIT', ...})` in
//! `lib/kernel/src/user_drv.erl`), taking `user` with it, so the pending
//! `io:format/1` raises `terminated` and later output to `user` is a `badarg`.
//! The default logger handler then falls back to stderr
//! (`logger_std_h:write_to_dev/2`). An uncaught failure in `-eval` halts the
//! boot with status 1.
//!
//! Each run is `sh -c '... | true'`, so the VM's stdout is a pipe whose reader
//! has exited long before the VM boots and writes. A report logged while the
//! boot is already halting races the halt in both runtimes, so the uncaught
//! leg compares only the lines `init` prints before halting.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use support::{Run, dream_bin, otp_root, run_bounded, scaled, tempdir};

/// Runs `erl <mode> -eval <eval>` with stdin null and stdout feeding an exited
/// reader. With `close_stderr`, stderr joins stdout on that pipe. Returns the
/// bounded run of the wrapping shell and the VM's exit status, which the shell
/// reports on its own stdout.
fn run_with_closed_stdout(
    dream: bool,
    otp: &Path,
    mode: &str,
    eval: &str,
    close_stderr: bool,
) -> (Run, i32) {
    let script = if close_stderr {
        r#"exec 3>&1; { "$@" 3>&- 2>&1; echo "vm-exit=$?" >&3; } | true"#
    } else {
        r#"exec 3>&1; { "$@" 3>&-; echo "vm-exit=$?" >&3; } | true"#
    };
    let dir = tempdir(if dream { "epipe-dream" } else { "epipe-otp" });
    let mut command = Command::new("sh");
    command.args(["-c", script, "sh"]);
    if dream {
        command.arg(dream_bin()).arg("erl");
    } else {
        command.arg(otp.join("bin/erl"));
    }
    command
        .args([mode, "-eval", eval])
        .current_dir(&dir)
        .env("DREAMVM_OTP_ROOT", otp)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off")
        .env("ERL_CRASH_DUMP_SECONDS", "0");
    let run = run_bounded(command, scaled(Duration::from_secs(8)));
    let label = if dream { "DREAM" } else { "OTP" };
    assert!(!run.timed_out, "{label} timed out:\n{}", run.combined());
    let status = run
        .stdout
        .lines()
        .find_map(|line| line.strip_prefix("vm-exit="))
        .and_then(|code| code.trim().parse().ok())
        .unwrap_or_else(|| panic!("{label}: no VM exit status:\n{}", run.combined()));
    (run, status)
}

/// The eval prints after `init`'s boot, so the pipe's reader is long gone.
const UNCAUGHT_EVAL: &str = "timer:sleep(200), io:format(\"x~n\"), halt(0).";

/// The lines `init` prints for a failed `-eval` before it halts. The slogan is
/// cut before `error_info`, whose map iteration order is unspecified.
fn boot_failure_lines(stderr: &str) -> Vec<String> {
    stderr
        .lines()
        .filter_map(|line| {
            let line = line.trim_end_matches('\r');
            if line.starts_with("Error! Failed to eval: ") {
                Some(line.to_owned())
            } else if line.starts_with("Runtime terminating during boot") {
                Some(line.split("{error_info,").next().unwrap_or(line).to_owned())
            } else {
                None
            }
        })
        .collect()
}

#[test]
fn closed_stdout_reader_fails_io_format_and_halts_boot_like_otp() {
    let Some(otp) = otp_root() else { return };
    let (stock, stock_status) =
        run_with_closed_stdout(false, &otp, "-noshell", UNCAUGHT_EVAL, false);
    let expected = boot_failure_lines(&stock.stderr);
    assert_eq!(stock_status, 1, "OTP oracle:\n{}", stock.stderr);
    assert_eq!(expected.len(), 2, "OTP oracle:\n{}", stock.stderr);
    assert!(
        expected[1].starts_with("Runtime terminating during boot ({terminated,[{io,format,"),
        "OTP oracle:\n{}",
        stock.stderr
    );
    let (dream, dream_status) =
        run_with_closed_stdout(true, &otp, "-noshell", UNCAUGHT_EVAL, false);
    assert_eq!(dream_status, stock_status, "DREAM:\n{}", dream.stderr);
    assert_eq!(
        boot_failure_lines(&dream.stderr),
        expected,
        "DREAM:\n{}\n=== OTP ===\n{}",
        dream.stderr,
        stock.stderr
    );
}

/// With stderr closed too, the halt still exits 1: the slogan write failing
/// must not turn the halt into an abort.
#[test]
fn closed_stdout_and_stderr_readers_halt_boot_with_status_1_like_otp() {
    let Some(otp) = otp_root() else { return };
    let (_, stock_status) = run_with_closed_stdout(false, &otp, "-noshell", UNCAUGHT_EVAL, true);
    assert_eq!(stock_status, 1, "OTP oracle");
    let (dream, dream_status) = run_with_closed_stdout(true, &otp, "-noshell", UNCAUGHT_EVAL, true);
    assert_eq!(dream_status, stock_status, "DREAM:\n{}", dream.combined());
}

/// A caught failure keeps the node running: `io:format/1` raises
/// `terminated`, `user` is gone, and both the writer-crash report and a later
/// log event fall back to stderr. `logger_std_h:filesync/1` waits for the
/// handler, and the lines are sorted because the report and the eval's own
/// stderr writes come from different processes.
#[test]
fn closed_stdout_reader_stops_user_and_logger_falls_back_to_stderr_like_otp() {
    let Some(otp) = otp_root() else { return };
    let eval = "Tag = fun({'EXIT', {R, [{M, F, A, I} | _]}}) -> \
                    {R, {M, F, A}, lists:sort(maps:to_list(proplists:get_value(error_info, I)))}; \
                    (O) -> O end, \
                timer:sleep(200), \
                First = (catch io:format(\"x~n\")), \
                Second = (catch io:put_chars(user, \"y\\n\")), \
                logger:error(\"logged after the writer crashed\"), \
                ok = logger_std_h:filesync(default), \
                io:format(standard_error, \"first -> ~0p~nsecond -> ~0p~n\", [Tag(First), Tag(Second)]), \
                halt(0).";
    let lines = |stderr: &str| {
        let mut lines: Vec<String> = stderr
            .lines()
            .filter(|line| !line.starts_with("=ERROR REPORT===="))
            .map(str::to_owned)
            .collect();
        lines.sort();
        lines
    };
    let (stock, stock_status) = run_with_closed_stdout(false, &otp, "-noinput", eval, false);
    let expected = lines(&stock.stderr);
    assert_eq!(stock_status, 0, "OTP oracle:\n{}", stock.stderr);
    for line in [
        "Writer crashed (epipe)",
        "logged after the writer crashed",
        "Failed to write log message to stdout, trying stderr",
    ] {
        assert!(
            expected.iter().any(|l| l == line),
            "OTP oracle lacks {line:?}:\n{}",
            stock.stderr
        );
    }
    assert!(
        expected
            .iter()
            .any(|l| l.starts_with("first -> {terminated,")),
        "OTP oracle:\n{}",
        stock.stderr
    );
    let (dream, dream_status) = run_with_closed_stdout(true, &otp, "-noinput", eval, false);
    assert_eq!(dream_status, stock_status, "DREAM:\n{}", dream.stderr);
    assert_eq!(
        lines(&dream.stderr),
        expected,
        "DREAM:\n{}\n=== OTP ===\n{}",
        dream.stderr,
        stock.stderr
    );
}
