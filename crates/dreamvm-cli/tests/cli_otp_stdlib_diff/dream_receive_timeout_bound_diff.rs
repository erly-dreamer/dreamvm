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
//! in milliseconds instead of waiting almost fifty days. Absolute BIF timers
//! accept a past or far-future time inside the monotonic clock's range and
//! reject one before its start or past its end.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_test::toolchain::OtpInstallation;

const WALL: Duration = Duration::from_secs(30);
const EXPECTED: &str = "[{negative,timeout_value},{noninteger,timeout_value},\
{over_32,timeout_value},{bigint,timeout_value},\
{queued_match_precedes_invalid,matched},{max_32,accepted},\
{bif_timers_wider,true},\
{abs_timer_bounds,[accepted,accepted,badarg,badarg,badarg]}]";

fn compact_term(output: &str) -> String {
    output
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect()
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
        .env("DREAMVM_OTP_ROOT", otp.root())
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

#[test]
fn receive_timeout_domain_matches_canonical_otp() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_support::fixtures::fixture_path("wait_timeout_test");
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
        "pinned C BEAM receive-timeout contract drifted"
    );

    let dream = support::run_bounded(dream_command(&otp, &fixture), WALL);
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
