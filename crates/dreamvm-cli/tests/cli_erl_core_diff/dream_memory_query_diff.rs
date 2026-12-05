//! The ordinary CLI reports the pinned memory-query semantics without test
//! certification or a private allocator feature. The existing real-BEAM
//! fixture checks categories, snapshot relationships, traversal and errors.

#[allow(unused_imports)]
use crate::support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

const WALL: Duration = Duration::from_secs(60);

fn run_ok(label: &str, command: Command, wall: Duration) -> support::Run {
    let run = support::run_bounded(command, wall);
    assert!(
        !run.timed_out && run.status.success(),
        "{label} timed_out={}, status={}:\nstdout:\n{}\nstderr:\n{}",
        run.timed_out,
        run.status,
        run.stdout,
        run.stderr,
    );
    run
}

fn result(output: &support::Run) -> String {
    // This fixture returns a list of atoms and booleans, plus the
    // `{Class, Reason}` diagnostic tuples its error rows produce when a call
    // fails with an unexpected exception class, so whitespace is formatting
    // rather than data. Keep every element and its original order.
    output
        .stdout
        .chars()
        .filter(|character| !character.is_ascii_whitespace())
        .collect()
}

#[test]
fn ordinary_run_memory_query_matches_pinned_otp() {
    let otp = support::canonical_otp().expect("pinned OTP must be installed");
    let fixture_dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-support/fixtures");
    let fixture = fixture_dir.join("memory_query_parity.beam");
    assert!(fixture.is_file(), "committed memory fixture must exist");

    let mut oracle = Command::new(otp.executable("erl").expect("pinned erl"));
    oracle
        .args(["+S", "1:1", "-noshell", "-boot", "no_dot_erlang", "-pz"])
        .arg(&fixture_dir)
        .args([
            "-eval",
            "io:format(\"~w~n\", [memory_query_parity:run()]), halt().",
        ]);
    let expected = run_ok("pinned OTP", oracle, WALL);

    let mut dream = Command::new(support::dream_bin());
    dream
        .arg("run")
        .arg(&fixture)
        .arg("memory_query_parity:run/0")
        .env("DREAMVM_OTP_ROOT", otp.root())
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    let actual = run_ok("ordinary DREAM CLI", dream, WALL);
    assert_eq!(
        result(&actual),
        result(&expected),
        "ordinary run must preserve the complete pinned memory fixture result"
    );
}
