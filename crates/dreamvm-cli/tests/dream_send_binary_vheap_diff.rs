//! A message of refc binaries charges the receiver's binary virtual heap as OTP does.
//!
//! The first probe sends three distinct binaries; its `bin_vheap_size` matches C
//! BEAM. The second sends one binary twice. OTP charges each copied reference,
//! while DREAM charges a carrier once, so that value is pinned to what the
//! detached delivery gave and recorded as a standing gap.

mod support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dreamvm_test_toolchain::OtpInstallation;

const WALL: Duration = Duration::from_secs(30);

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
        .arg("-eval")
        .arg("io:format(\"~w~n\", [send_binary_vheap:run()]), halt(0).");
    command
}

fn dream_command(otp: &OtpInstallation, fixture: &Path) -> Command {
    let mut command = Command::new(support::dream_bin());
    command
        .arg("run")
        .arg(fixture)
        .arg("send_binary_vheap:run/0")
        .env("DREAM_OTP_ROOT", otp.root())
        .env("DREAM_SCHEDULERS", "1")
        .env("DREAM_LOG", "off")
        .env("RUST_LOG", "off");
    command
}

fn sizes(output: &str) -> Vec<String> {
    compact_term(output)
        .trim_matches(|c| c == '[' || c == ']')
        .split(',')
        .map(str::to_owned)
        .collect()
}

#[test]
fn dream_binary_message_vheap_matches_otp_for_distinct_carriers() {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let fixture = dreamvm_test_fixtures::fixture_path("send_binary_vheap");
    let fixture_dir = fixture.parent().expect("fixture has a parent directory");
    let oracle = support::run_bounded(otp_command(&otp, fixture_dir), WALL);
    assert!(
        !oracle.timed_out && oracle.status.success(),
        "C BEAM probe failed\nstdout:\n{}\nstderr:\n{}",
        oracle.stdout,
        oracle.stderr
    );
    let dream = support::run_bounded(dream_command(&otp, &fixture), WALL);
    assert!(
        !dream.timed_out && dream.status.success(),
        "DREAM probe failed\nstdout:\n{}\nstderr:\n{}",
        dream.stdout,
        dream.stderr
    );
    let (oracle, dream) = (sizes(&oracle.stdout), sizes(&dream.stdout));
    assert_eq!(dream[0], oracle[0], "distinct carriers match C BEAM");
    assert_eq!(
        dream[1], "149",
        "a repeated carrier is charged once, as the detached delivery did"
    );
}
