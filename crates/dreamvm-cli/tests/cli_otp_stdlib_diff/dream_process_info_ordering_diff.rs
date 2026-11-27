//! Cross-process `process_info/1,2` ordering differential against pinned OTP 29.0.5.
//!
//! The committed real BEAM fixture (`sources/process_info_ordering.erl`) pins
//! `process_info_aux` / `erts_proc_sig_send_process_info_request`
//! (`erts/emulator/beam/erl_bif_info.c`, `erl_proc_sig_queue.c`): a request for
//! another process is a signal the target answers from its own state, after
//! every signal the caller sent it earlier. A `resume_process/1`, a message, or a
//! link the caller just sent is therefore already visible. The other process's
//! messages, links, dictionary, and sequential trace token are its real values,
//! a dead process answers `undefined`, and a bad item fails `badarg`.
//!
//! The program prints its own pid-free result, so both engines' stdout compares
//! byte for byte. It runs on one scheduler and on four.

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
        .args(["-eval", "process_info_ordering:run(), halt(0)."]);
    command
}

fn dream_command(otp: &OtpInstallation, fixture: &Path, schedulers: &str) -> Command {
    let mut command = Command::new(support::dream_bin());
    command
        .arg("run")
        .arg(fixture)
        .arg("process_info_ordering:run/0")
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
        "{engine} process_info probe failed: {:?} (timed out: {})\nstdout:\n{}\nstderr:\n{}",
        run.status,
        run.timed_out,
        run.stdout,
        run.stderr
    );
    run.stdout
        .lines()
        .find(|line| line.starts_with("[{after_resume,"))
        .unwrap_or_else(|| panic!("{engine} printed no result line:\n{}", run.stdout))
        .to_owned()
}

#[test]
fn cross_process_info_is_signal_ordered_like_canonical_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_support::fixtures::fixture_path("process_info_ordering");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");

    for schedulers in ["1", "4"] {
        let oracle = support::run_bounded(otp_command(&otp, fixture_dir, schedulers), WALL);
        let expected = result_line("C BEAM", &oracle);
        assert!(
            expected.contains("{messages,{{messages,[one,two]},{message_queue_len,2}}}"),
            "OTP sanity: messages sent before the request are visible; got:\n{expected}"
        );

        let dream = support::run_bounded(dream_command(&otp, &fixture, schedulers), WALL);
        let actual = result_line("DREAM", &dream);
        assert_eq!(
            actual, expected,
            "DREAM cross-process process_info diverged from C BEAM on {schedulers} scheduler(s)"
        );
    }
}
