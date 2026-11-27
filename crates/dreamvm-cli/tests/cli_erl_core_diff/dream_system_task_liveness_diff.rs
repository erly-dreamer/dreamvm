//! Public system-task liveness differential against pinned OTP 29.0.5.
//!
//! `garbage_collect/1` and `check_process_code/2` both request target-process
//! system work. The fixture sweeps every visible local process under one
//! scheduler, which includes DREAM's lifecycle-only runtime helper. Each call
//! has a short Erlang-level bound, and the whole executable is bounded here,
//! so a lost target wake reports a finite mismatch instead of wedging CI.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_test::toolchain::OtpInstallation;

const WALL: Duration = Duration::from_secs(30);
const EXPECTED: &str = "[{schedulers,1},{garbage_collect,true},{check_process_code,true}]";

fn compact_term(output: &str) -> String {
    output
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect()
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
        .env("DREAMVM_OTP_ROOT", otp.root())
        .env("DREAMVM_SCHEDULERS", "1")
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

#[test]
fn public_system_tasks_complete_for_every_visible_process() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_support::fixtures::fixture_path("system_task_liveness");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");

    let oracle = support::run_bounded(otp_command(&otp, fixture_dir), WALL);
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

    let dream = support::run_bounded(dream_command(&otp, &fixture), WALL);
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
