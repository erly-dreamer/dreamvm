//! `suspend_process/1,2`, `resume_process/1`, and `process_display/2`
//! differential against pinned OTP 29.0.5.
//!
//! The committed real BEAM fixture (`sources/process_suspend_resume.erl`) pins
//! `erts_internal_suspend_process_2` and `resume_process_1`
//! (`erts/emulator/beam/erl_process.c`), the suspend replies of
//! `sync_suspend_reply` (`erl_proc_sig_queue.c`), the BIF-timer pause of
//! `erts_pause_bif_timers` (`erl_hl_timer.c`), and
//! `erts_internal_process_display_2` (`erl_bif_info.c`):
//!
//! - Suspend counts are per suspender; `unless_suspending` does not add one.
//! - A suspended process runs no code. Its `receive ... after` timer and the BIF
//!   timers addressed to its pid wait out the suspension, and a BIF timer started
//!   during it is paused at once, so its reference reads `false`.
//! - Asynchronous requests reply `suspended`, `not_suspended`, or `badarg`.
//! - A suspender's holds end when it exits; a suspendee's exit makes
//!   `resume_process/1` fail.
//! - `process_display/2` answers `true` for the caller and another live process.
//!
//! The program prints its own pid-free result (the dumps go to stderr), so both
//! engines' stdout compares byte for byte. It runs on one scheduler and on four.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_test::toolchain::OtpInstallation;

const WALL: Duration = Duration::from_secs(20);

fn otp_command(otp: &OtpInstallation, fixture_dir: &Path, schedulers: &str) -> Command {
    let mut command = Command::new(otp.executable("erl").expect("pinned erl"));
    command
        .args([
            "+S",
            schedulers,
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-pz",
        ])
        .arg(fixture_dir)
        .args(["-eval", "process_suspend_resume:run(), halt(0)."]);
    command
}

fn dream_command(otp: &OtpInstallation, fixture: &Path, schedulers: &str) -> Command {
    let mut command = Command::new(support::dream_bin());
    command
        .arg("run")
        .arg(fixture)
        .arg("process_suspend_resume:run/0")
        .env("DREAMVM_OTP_ROOT", otp.root())
        .env("DREAMVM_SCHEDULERS", schedulers)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

/// The program's own result line; `dreamvm run` also prints the `ok` it returns.
fn result_line(engine: &str, run: &support::Run) -> String {
    assert!(
        !run.timed_out && run.status.success(),
        "{engine} suspend probe failed: {:?} (timed out: {})\nstdout:\n{}\nstderr:\n{}",
        run.status,
        run.timed_out,
        run.stdout,
        run.stderr
    );
    run.stdout
        .lines()
        .find(|line| line.starts_with("[{counting,"))
        .unwrap_or_else(|| panic!("{engine} printed no result line:\n{}", run.stdout))
        .to_owned()
}

#[test]
fn suspend_resume_and_display_match_canonical_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_support::fixtures::fixture_path("process_suspend_resume");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");

    for schedulers in ["1", "4"] {
        let oracle = support::run_bounded(otp_command(&otp, fixture_dir, schedulers), WALL);
        let expected = result_line("C BEAM", &oracle);
        assert!(
            expected.contains("{timers,[false,false,quiet,timed_out,got_m]}"),
            "OTP sanity: suspension pauses receive and BIF timers; got:\n{expected}"
        );

        let dream = support::run_bounded(dream_command(&otp, &fixture, schedulers), WALL);
        let actual = result_line("DREAM", &dream);
        assert_eq!(
            actual, expected,
            "DREAM suspend/resume diverged from C BEAM on {schedulers} scheduler(s)"
        );
    }
}
