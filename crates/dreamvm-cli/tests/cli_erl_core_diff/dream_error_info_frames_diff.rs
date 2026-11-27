//! `erlang:error/2,3` top-frame differential against pinned OTP 29.0.5.
//!
//! The committed real BEAM fixture (`sources/error_info_frames.erl`) pins three
//! OTP rules for the frame an error raised through `error/3` produces:
//!
//! - `error_3` (`erts/emulator/beam/bif.c`) keeps only a proper list of
//!   `{error_info, Map}` options, the last one winning; any other option list
//!   raises exactly as `error/2` would.
//! - `erts_build_mfa_item` (`utils.c`) places the frame's `{file, _}, {line, _}`
//!   before `{error_info, Map}`.
//! - OTP embeds its preloaded modules without their `Line` chunk (`make_preload`),
//!   so a frame of an `erlang.beam` wrapper such as `erlang:system_monitor/1`
//!   carries `error_info` but no location.
//!
//! The program prints its own normalized result, so both engines' stdout
//! compares byte for byte. It runs on one scheduler and on four.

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
        .args(["-eval", "error_info_frames:run(), halt(0)."]);
    command
}

fn dream_command(otp: &OtpInstallation, fixture: &Path, schedulers: &str) -> Command {
    let mut command = Command::new(support::dream_bin());
    command
        .arg("run")
        .arg(fixture)
        .arg("error_info_frames:run/0")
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
        "{engine} error-frame probe failed: {:?} (timed out: {})\nstdout:\n{}\nstderr:\n{}",
        run.status,
        run.timed_out,
        run.stdout,
        run.stderr
    );
    run.stdout
        .lines()
        .find(|line| line.starts_with("[{error,badarg,error_info_frames,error_with_info,"))
        .unwrap_or_else(|| panic!("{engine} printed no result line:\n{}", run.stdout))
        .to_owned()
}

#[test]
fn error_info_frames_match_canonical_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_support::fixtures::fixture_path("error_info_frames");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");

    for schedulers in ["1", "4"] {
        let oracle = support::run_bounded(otp_command(&otp, fixture_dir, schedulers), WALL);
        let expected = result_line("C BEAM", &oracle);
        assert!(
            expected.contains("{error,badarg,erlang,system_monitor,[foo],[{error_info,[{module,erl_erts_errors}]}]}"),
            "OTP sanity: preloaded wrapper frames carry no location; got:\n{expected}"
        );

        let dream = support::run_bounded(dream_command(&otp, &fixture, schedulers), WALL);
        let actual = result_line("DREAM", &dream);
        assert_eq!(
            actual, expected,
            "DREAM error frames diverged from C BEAM on {schedulers} scheduler(s)"
        );
    }
}
