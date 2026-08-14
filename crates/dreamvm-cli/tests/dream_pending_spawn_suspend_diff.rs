//! Public pending-spawn suspension differential against pinned OTP 29.0.5.
//!
//! The committed real BEAM fixture uses one scheduler, spawns a child, and
//! suspends it before the parent yields. Both engines must preserve that hold
//! while the child's execution state is activated: no child code runs until
//! `resume_process/1`, and `process_info/2` reports `suspended` on both sides
//! of the activation boundary. A second same-slot child is suspended, resumed,
//! and inspected before activation; its task-backed `current_function` must be
//! `timer:sleep/1` rather than the taskless fallback.

mod support;

use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use dreamvm_test_toolchain::OtpInstallation;

const WALL: Duration = Duration::from_secs(30);
const EXPECTED: &str = "{suspended,suspended,held,started,waiting,normal,{timer,sleep,1}}";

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
        .expect("spawn pending-suspend probe");
    let mut timed_out = false;
    loop {
        match child.try_wait().expect("poll pending-suspend probe") {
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
        .expect("collect pending-suspend probe");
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
        .filter(|character| !character.is_ascii_whitespace())
        .collect()
}

fn canonical_otp() -> Option<OtpInstallation> {
    let otp = match OtpInstallation::discover() {
        Ok(otp) => otp,
        Err(error) if error.is_absent() => {
            eprintln!("SKIP: pending-spawn suspension differential requires pinned OTP: {error}");
            return None;
        }
        Err(error) => panic!("pinned OTP discovery failed: {error}"),
    };
    otp.require_pinned_version()
        .expect("pending-spawn suspension oracle must use the workspace OTP pin");
    otp.require_canonical_beam()
        .expect("pending-spawn suspension oracle must be C BEAM");
    Some(otp)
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
        .env("DREAM_OTP_ROOT", otp.root())
        .env("DREAM_SCHEDULERS", "1")
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn assert_run(run: &Run, engine: &str) {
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
    let Some(otp) = canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_fixtures::fixture_path("pending_spawn_suspend");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");

    let oracle = run_bounded(otp_command(&otp, fixture_dir));
    assert_run(&oracle, "C BEAM");

    let dream = run_bounded(dream_command(&otp, &fixture));
    assert_run(&dream, "DREAM");
    assert_eq!(
        compact_term(&dream.stdout),
        compact_term(&oracle.stdout),
        "DREAM pending-spawn suspension diverged from canonical C BEAM"
    );
}
