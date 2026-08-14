//! Public system-task liveness differential against pinned OTP 29.0.5.
//!
//! `garbage_collect/1` and `check_process_code/2` both request target-process
//! system work. The fixture sweeps every visible local process under one
//! scheduler, which includes DREAM's lifecycle-only runtime helper. Each call
//! has a short Erlang-level bound, and the whole executable is bounded here,
//! so a lost target wake reports a finite mismatch instead of wedging CI.

mod support;

use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use dreamvm_test_toolchain::OtpInstallation;

const WALL: Duration = Duration::from_secs(30);
const EXPECTED: &str = "[{schedulers,1},{garbage_collect,true},{check_process_code,true}]";

struct Run {
    status: ExitStatus,
    stdout: String,
    stderr: String,
    timed_out: bool,
}

fn run_bounded(mut command: Command) -> Run {
    let started = Instant::now();
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn system-task liveness probe");
    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll system-task liveness probe") {
            Some(_) => break,
            None if started.elapsed() >= WALL => {
                let _ = child.kill();
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
    let output = child
        .wait_with_output()
        .expect("collect system-task liveness probe");
    Run {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        timed_out,
    }
}

fn compact_term(output: &str) -> String {
    output
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect()
}

fn canonical_otp() -> Option<OtpInstallation> {
    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(error) if error.is_absent() => {
            eprintln!("SKIP: system-task liveness differential requires pinned OTP: {error}");
            return None;
        }
        Err(error) => panic!("pinned OTP discovery failed: {error}"),
    };
    otp.require_pinned_version()
        .expect("system-task liveness oracle must use the workspace OTP pin");
    otp.require_canonical_beam()
        .expect("system-task liveness oracle must be C BEAM");
    Some(otp)
}

fn otp_command(otp: &OtpInstallation, fixture_dir: &Path) -> Command {
    let mut command = Command::new(otp.executable("erl").expect("pinned erl"));
    command
        .args(["+S", "1:1", "-noshell", "-boot", "no_dot_erlang", "-pz"])
        .arg(fixture_dir)
        .args([
            "-eval",
            "io:format(\"~0p~n\", [system_task_liveness:report()]), halt(0).",
        ]);
    command
}

fn dream_command(otp: &OtpInstallation, fixture: &Path) -> Command {
    let mut command = Command::new(support::dream_bin());
    command
        .arg("run")
        .arg(fixture)
        .arg("system_task_liveness:report/0")
        .env("DREAM_OTP_ROOT", otp.root())
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

#[test]
fn public_system_tasks_complete_for_every_visible_process() {
    let Some(otp) = canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_fixtures::fixture_path("system_task_liveness");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");

    let oracle = run_bounded(otp_command(&otp, fixture_dir));
    assert!(!oracle.timed_out, "C BEAM oracle exceeded {WALL:?}");
    assert!(
        oracle.status.success(),
        "C BEAM oracle failed:\n{}",
        oracle.stderr
    );
    assert_eq!(
        compact_term(&oracle.stdout),
        EXPECTED,
        "pinned C BEAM system-task liveness contract drifted"
    );

    let dream = run_bounded(dream_command(&otp, &fixture));
    assert!(
        !dream.timed_out,
        "DREAM exceeded {WALL:?}; target system work may have lost its wake"
    );
    assert!(dream.status.success(), "DREAM failed:\n{}", dream.stderr);
    assert_eq!(
        compact_term(&dream.stdout),
        compact_term(&oracle.stdout),
        "DREAM public system tasks must complete like C BEAM"
    );
}
