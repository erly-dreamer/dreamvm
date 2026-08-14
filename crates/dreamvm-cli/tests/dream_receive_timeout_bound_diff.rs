//! Receive-after timeout-domain differential against pinned OTP 29.0.5.
//!
//! OTP gives the receive instruction a 32-bit millisecond domain. This differs
//! from `send_after` and `start_timer`, whose domain reaches the monotonic-clock
//! end. The committed fixture exercises negative and non-integer inputs, the
//! first integer above the receive bound, a larger bigint, the accepted maximum,
//! message-first validation precedence, and both wider BIF timers.
//!
//! Every invalid receive that reaches the wait path has a short BIF timer ready
//! to release it if an engine incorrectly parks. The queued-match row proves a
//! receive selects a matching message before it validates the timeout. The
//! maximum accepted value uses the same wakeup. A regression therefore finishes
//! in milliseconds instead of waiting almost fifty days.

mod support;

use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use dreamvm_test_toolchain::OtpInstallation;

const WALL: Duration = Duration::from_secs(30);
const EXPECTED: &str = "[{negative,timeout_value},{noninteger,timeout_value},\
{over_32,timeout_value},{bigint,timeout_value},\
{queued_match_precedes_invalid,matched},{max_32,accepted},\
{bif_timers_wider,true}]";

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
        .expect("spawn receive-timeout probe");
    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll receive-timeout probe") {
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
        .expect("collect receive-timeout probe");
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
            eprintln!("SKIP: receive-timeout differential requires pinned OTP: {error}");
            return None;
        }
        Err(error) => panic!("pinned OTP discovery failed: {error}"),
    };
    otp.require_pinned_version()
        .expect("receive-timeout oracle must use the workspace OTP pin");
    otp.require_canonical_beam()
        .expect("receive-timeout oracle must be C BEAM");
    Some(otp)
}

fn otp_command(otp: &OtpInstallation, fixture_dir: &Path) -> Command {
    let mut command = Command::new(otp.executable("erl").expect("pinned erl"));
    command
        .args(["-noshell", "-boot", "no_dot_erlang", "-pz"])
        .arg(fixture_dir)
        .args([
            "-eval",
            "io:format(\"~0p~n\", [wait_timeout_test:timeout_bound_report()]), halt(0).",
        ]);
    command
}

fn dream_command(otp: &OtpInstallation, fixture: &Path) -> Command {
    let mut command = Command::new(support::dream_bin());
    command
        .arg("run")
        .arg(fixture)
        .arg("wait_timeout_test:timeout_bound_report/0")
        .env("DREAM_OTP_ROOT", otp.root())
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

#[test]
fn receive_timeout_domain_matches_canonical_otp() {
    let Some(otp) = canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_fixtures::fixture_path("wait_timeout_test");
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
        "pinned C BEAM receive-timeout contract drifted"
    );

    let dream = run_bounded(dream_command(&otp, &fixture));
    assert!(
        !dream.timed_out,
        "DREAM exceeded {WALL:?}; an invalid receive may have parked"
    );
    assert!(dream.status.success(), "DREAM failed:\n{}", dream.stderr);
    assert_eq!(
        compact_term(&dream.stdout),
        compact_term(&oracle.stdout),
        "DREAM receive and BIF timer domains must match C BEAM"
    );
}
