//! Public pending-spawn suspension differential against pinned OTP 29.0.5.
//!
//! The committed real BEAM fixture uses one scheduler, spawns a child, and
//! suspends it before the parent yields. Both engines must preserve that hold
//! while the child's execution state is activated: no child code runs until
//! `resume_process/1`, and `process_info/2` reports `suspended` on both sides
//! of the activation boundary. A second same-slot child is suspended, resumed,
//! and inspected before activation; its task-backed `current_function` must be
//! `timer:sleep/1` rather than the taskless fallback.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_test::toolchain::OtpInstallation;

const WALL: Duration = Duration::from_secs(30);
const EXPECTED: &str = "{suspended,suspended,held,started,waiting,normal,{timer,sleep,1}}";

fn compact_term(output: &str) -> String {
    output
        .chars()
        .filter(|character| !character.is_ascii_whitespace())
        .collect()
}

fn otp_command(otp: &OtpInstallation, fixture_dir: &Path) -> Command {
    let mut command = Command::new(otp.executable("erl").expect("pinned erl"));
    command
        .args(["+S", "1:1", "-noshell", "-boot", "no_dot_erlang", "-pz"])
        .arg(fixture_dir)
        .args([
            "-eval",
            "io:format(\"~0p~n\", [pending_spawn_suspend:run()]), halt(0).",
        ]);
    command
}

fn dream_command(otp: &OtpInstallation, fixture: &Path) -> Command {
    let mut command = Command::new(support::dream_bin());
    command
        .arg("run")
        .arg(fixture)
        .arg("pending_spawn_suspend:run/0")
        .env("DREAMVM_OTP_ROOT", otp.root())
        .env("DREAMVM_SCHEDULERS", "1")
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn assert_run(run: &support::Run, engine: &str) {
    assert!(
        !run.timed_out,
        "{engine} pending-spawn suspension probe exceeded {WALL:?}\n\
         stdout:\n{}\nstderr:\n{}",
        run.stdout, run.stderr
    );
    assert!(
        run.status.success(),
        "{engine} pending-spawn suspension probe failed: {:?}\n\
         stdout:\n{}\nstderr:\n{}",
        run.status,
        run.stdout,
        run.stderr
    );
    assert_eq!(
        compact_term(&run.stdout),
        EXPECTED,
        "{engine} pending-spawn suspension contract drifted"
    );
}

#[test]
fn suspended_pending_child_matches_canonical_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_support::fixtures::fixture_path("pending_spawn_suspend");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");

    let oracle = support::run_bounded(otp_command(&otp, fixture_dir), WALL);
    assert_run(&oracle, "C BEAM");

    let dream = support::run_bounded(dream_command(&otp, &fixture), WALL);
    assert_run(&dream, "DREAM");
    assert_eq!(
        compact_term(&dream.stdout),
        compact_term(&oracle.stdout),
        "DREAM pending-spawn suspension diverged from canonical C BEAM"
    );
}
