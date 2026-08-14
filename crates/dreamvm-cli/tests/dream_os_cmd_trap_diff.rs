//! `os:cmd/{1,2}` framing and process-lifecycle differential.
//!
//! The committed fixture is compiled by the pinned OTP toolchain and runs
//! unchanged on canonical C BEAM and DREAM. The surface cases cover bounded
//! reads, one ordered output pipe, framed completion, status precedence, and
//! arbitrary-precision status decoding. They also cover synchronous validation.
//! The lifecycle cases cover scheduler progress, caller death, child
//! continuation, and reaping. Every VM has a wall bound, and every shell
//! command is finite or exits when its output pipe closes.

#![cfg(unix)]

mod support;

use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use dreamvm_test_toolchain::OtpInstallation;

const WALL: Duration = Duration::from_secs(20);

struct Run {
    status: ExitStatus,
    output: String,
    timed_out: bool,
}

fn canonical_otp() -> Option<OtpInstallation> {
    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(error) if error.is_absent() => {
            eprintln!("SKIP: os:cmd differential requires pinned OTP: {error}");
            return None;
        }
        Err(error) => panic!("pinned OTP discovery failed: {error}"),
    };
    otp.require_pinned_version()
        .expect("os:cmd oracle must use the workspace OTP pin");
    otp.require_canonical_beam()
        .expect("os:cmd oracle must be C BEAM");
    Some(otp)
}

fn run_bounded(mut command: Command) -> Run {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn os:cmd probe");
    let deadline = Instant::now() + WALL;
    let timed_out = loop {
        match child.try_wait().expect("poll os:cmd probe") {
            Some(_) => break false,
            None if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            None => {
                let _ = child.kill();
                break true;
            }
        }
    };
    let output = child.wait_with_output().expect("collect os:cmd probe");
    Run {
        status: output.status,
        output: format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
        timed_out,
    }
}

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
        .env("DREAM_OS_CMD_PROBE_DIR", directory);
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
        .env("DREAM_OTP_ROOT", otp.root())
        .env("DREAM_OS_CMD_PROBE_DIR", directory)
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn require_complete(label: &str, run: &Run, rows: usize) -> Vec<String> {
    assert!(!run.timed_out, "{label} exceeded {WALL:?}:\n{}", run.output);
    assert!(
        run.status.success(),
        "{label} failed with {}:\n{}",
        run.status,
        run.output
    );
    let result = support::result_lines(&run.output);
    assert_eq!(
        result.len(),
        rows,
        "{label} produced an incomplete transcript:\n{}",
        run.output
    );
    result
}

#[test]
fn os_cmd_framing_and_status_match_otp() {
    let Some(otp) = canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_fixtures::fixture_path("os_cmd_trap_parity");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");
    let directory = support::tempdir("os-cmd-surface");
    let otp_run = run_bounded(otp_command(&otp, fixture_dir, "surface", &directory));
    let expected = require_complete("OTP os:cmd surface", &otp_run, 25);
    let dream_run = run_bounded(dream_command(&otp, &fixture, "surface", &directory));
    let actual = require_complete("DREAM os:cmd surface", &dream_run, 25);
    support::assert_result_lines_match(
        &actual,
        &expected,
        &dream_run.output,
        "os:cmd framed surface",
    );
}

#[test]
fn os_cmd_wait_and_caller_lifecycle_match_otp() {
    let Some(otp) = canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_fixtures::fixture_path("os_cmd_trap_parity");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");
    let otp_directory = support::tempdir("otp-os-cmd-lifecycle");
    let dream_directory = support::tempdir("dream-os-cmd-lifecycle");
    let otp_run = run_bounded(otp_command(&otp, fixture_dir, "lifecycle", &otp_directory));
    let expected = require_complete("OTP os:cmd lifecycle", &otp_run, 6);
    let dream_run = run_bounded(dream_command(&otp, &fixture, "lifecycle", &dream_directory));
    let actual = require_complete("DREAM os:cmd lifecycle", &dream_run, 6);
    support::assert_result_lines_match(
        &actual,
        &expected,
        &dream_run.output,
        "os:cmd caller lifecycle",
    );
}

#[test]
fn killed_quiet_os_cmd_releases_its_blocking_worker() {
    let Some(otp) = canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_fixtures::fixture_path("os_cmd_trap_parity");
    let directory = support::tempdir("os-cmd-worker");
    let dream_run = run_bounded(dream_command(&otp, &fixture, "worker", &directory));
    let actual = require_complete("DREAM os:cmd worker cancellation", &dream_run, 2);
    assert_eq!(
        actual,
        ["quiet_worker_released|true", "worker_stays_released|true"],
        "quiet os:cmd retained a blocking worker:\n{}",
        dream_run.output
    );
}
