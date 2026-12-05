//! `os:cmd/{1,2}` framing and process-lifecycle differential.
//!
//! The committed fixture is compiled by the pinned OTP toolchain and runs
//! unchanged on canonical C BEAM and DREAM. The surface cases cover bounded
//! reads, one ordered output pipe, framed completion, status precedence, and
//! arbitrary-precision status decoding. They also cover synchronous validation.
//! The lifecycle cases cover scheduler progress, caller death, child
//! continuation, and reaping. Every VM has a wall bound, and every shell
//! command is finite or exits when its output pipe closes.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_test::toolchain::OtpInstallation;

const WALL: Duration = Duration::from_secs(20);

fn otp_command(
    otp: &OtpInstallation,
    fixture_dir: &Path,
    function: &str,
    directory: &Path,
) -> Command {
    let mut command = Command::new(otp.executable("erl").expect("pinned erl"));
    command
        .args(["+S", "1:1", "-noshell", "-boot", "no_dot_erlang", "-pz"])
        .arg(fixture_dir)
        .args([
            "-eval",
            &format!("os_cmd_trap_parity:{function}(), halt(0)."),
        ])
        .env("DREAMVM_OS_CMD_PROBE_DIR", directory);
    command
}

fn dream_command(
    otp: &OtpInstallation,
    fixture: &Path,
    function: &str,
    directory: &Path,
) -> Command {
    let mut command = Command::new(support::dream_bin());
    command
        .arg("run")
        .arg(fixture)
        .arg(format!("os_cmd_trap_parity:{function}/0"))
        .env("DREAMVM_OTP_ROOT", otp.root())
        .env("DREAMVM_OS_CMD_PROBE_DIR", directory)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn require_complete(label: &str, run: &support::Run, rows: usize) -> Vec<String> {
    assert!(
        !run.timed_out,
        "{label} exceeded {WALL:?}:\n{}",
        run.combined()
    );
    assert!(
        run.status.success(),
        "{label} failed with {}:\n{}",
        run.status,
        run.combined()
    );
    let result = support::result_lines(&run.combined());
    assert_eq!(
        result.len(),
        rows,
        "{label} produced an incomplete transcript:\n{}",
        run.combined()
    );
    result
}

#[test]
fn os_cmd_framing_and_status_match_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_support::fixtures::fixture_path("os_cmd_trap_parity");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");
    let directory = support::tempdir("os-cmd-surface");
    let otp_run = support::run_bounded(otp_command(&otp, fixture_dir, "surface", &directory), WALL);
    let expected = require_complete("OTP os:cmd surface", &otp_run, 25);
    let dream_run =
        support::run_bounded(dream_command(&otp, &fixture, "surface", &directory), WALL);
    let actual = require_complete("DREAM os:cmd surface", &dream_run, 25);
    support::assert_result_lines_match(
        &actual,
        &expected,
        &dream_run.combined(),
        "os:cmd framed surface",
    );
}

#[test]
fn os_cmd_wait_and_caller_lifecycle_match_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_support::fixtures::fixture_path("os_cmd_trap_parity");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");
    let otp_directory = support::tempdir("otp-os-cmd-lifecycle");
    let dream_directory = support::tempdir("dream-os-cmd-lifecycle");
    let otp_run = support::run_bounded(
        otp_command(&otp, fixture_dir, "lifecycle", &otp_directory),
        WALL,
    );
    let expected = require_complete("OTP os:cmd lifecycle", &otp_run, 6);
    let dream_run = support::run_bounded(
        dream_command(&otp, &fixture, "lifecycle", &dream_directory),
        WALL,
    );
    let actual = require_complete("DREAM os:cmd lifecycle", &dream_run, 6);
    // The fixture confirms the shell is up before its timed receive, so
    // both engines must observe scheduler progress while the caller is
    // parked in os:cmd; command_finished inside the 200 ms window would
    // mean the call returned without running the sleep.
    for (label, rows) in [("OTP", &expected), ("DREAM", &actual)] {
        assert!(
            rows.iter()
                .any(|row| row == "same_scheduler_progress|scheduler_progress"),
            "{label} os:cmd lifecycle did not observe scheduler progress \
             while the caller was parked: {rows:?}"
        );
    }
    support::assert_result_lines_match(
        &actual,
        &expected,
        &dream_run.combined(),
        "os:cmd caller lifecycle",
    );
}
