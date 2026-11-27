//! `exit_signal/2,3`, `exit/3`, and `link/2` differential against pinned OTP 29.0.5.
//!
//! The committed real BEAM fixture (`sources/process_exit_signal_options.erl`)
//! pins the OTP 28/29 signal options from `send_exit_signal_bif`, `link_opt`, and
//! `erts_link_opts` (`erts/emulator/beam/bif.c`) and their receive-side handling
//! in `handle_exit_signal` (`erts/emulator/beam/erl_proc_sig_queue.c`):
//!
//! - `exit_signal/2` has none of `exit/2`'s self-suicide quirk. A signal a
//!   process sends itself is handled at its next receive, so code after the call
//!   runs, `normal` is ignored unless trapping, and a trapped signal keeps its
//!   place relative to messages the process sent itself around it.
//! - An exit signal to an active priority alias, sent with `[priority]`, becomes
//!   a priority `'EXIT'` message ahead of queued messages. An inactive alias or an
//!   ordinary reference names no process.
//! - `link/2` with `[priority]` makes a trapped exit over that link a priority
//!   message; `link/1` on the same link clears it.
//! - A `procs` tracer sees every `link` attempt, valid or not.
//! - Malformed option lists fail `badarg` with `cause => badopt`.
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
        .args(["-eval", "process_exit_signal_options:run(), halt(0)."]);
    command
}

fn dream_command(otp: &OtpInstallation, fixture: &Path, schedulers: &str) -> Command {
    let mut command = Command::new(support::dream_bin());
    command
        .arg("run")
        .arg(fixture)
        .arg("process_exit_signal_options:run/0")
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
        "{engine} exit-signal probe failed: {:?} (timed out: {})\nstdout:\n{}\nstderr:\n{}",
        run.status,
        run.timed_out,
        run.stdout,
        run.stderr
    );
    run.stdout
        .lines()
        .find(|line| line.starts_with("[{self_signals,"))
        .unwrap_or_else(|| panic!("{engine} printed no result line:\n{}", run.stdout))
        .to_owned()
}

#[test]
fn exit_signal_and_link_options_match_canonical_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_support::fixtures::fixture_path("process_exit_signal_options");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");

    for schedulers in ["1", "4"] {
        let oracle = support::run_bounded(otp_command(&otp, fixture_dir, schedulers), WALL);
        let expected = result_line("C BEAM", &oracle);
        assert!(
            expected.contains("{alias_signals,[{normal,[[{'EXIT',self,boom},m1,m2]]}"),
            "OTP sanity: a priority alias exit overtakes queued messages; got:\n{expected}"
        );

        let dream = support::run_bounded(dream_command(&otp, &fixture, schedulers), WALL);
        let actual = result_line("DREAM", &dream);
        assert_eq!(
            actual, expected,
            "DREAM exit-signal and link options diverged from C BEAM on {schedulers} scheduler(s)"
        );
    }
}
