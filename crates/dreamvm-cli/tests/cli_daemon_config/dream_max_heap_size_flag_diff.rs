//! The `max_heap_size` and `message_queue_data` settings surface against the
//! pinned OTP: option parsing and badarg rules for `process_flag/2`,
//! `spawn_opt/2`, and `system_flag/2`, the settings `process_info/2` and
//! `system_info/1` read back, the `killed` exit reason, and the shape of the
//! logged maximum-heap-size report.
//!
//! The `max_heap_size_flag` fixture prints maps as sorted pair lists, so these
//! comparisons do not depend on map key order.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use std::time::Duration;

const WALL: Duration = Duration::from_secs(30);
const MODULE: &str = "max_heap_size_flag";

fn compact(output: &str) -> String {
    output
        .chars()
        .filter(|character| !character.is_ascii_whitespace())
        .collect()
}

fn compare_entry(entry: &str) {
    let Some(otp) = support::canonical_otp() else {
        return;
    };
    let directory = support::tempdir("max-heap-flag");
    std::fs::write(
        directory.join(format!("{MODULE}.beam")),
        dreamvm_test_support::fixtures::fixture_bytes(MODULE),
    )
    .expect("stage the committed max_heap_size_flag fixture");
    // `report` needs the logger, so both engines boot the ordinary node.
    let eval = format!("io:format(\"~0p~n\", [{MODULE}:run({entry})]), halt(0).");

    let mut reference = Command::new(otp.executable("erl").expect("pinned erl"));
    reference
        .args(["-noshell", "-boot", "no_dot_erlang", "-pz"])
        .arg(&directory)
        .args(["-eval", &eval]);
    let oracle = support::run_bounded(reference, WALL);
    assert!(
        !oracle.timed_out && oracle.status.success(),
        "C BEAM {entry} failed: {:?}, timed out: {}\nstdout:\n{}\nstderr:\n{}",
        oracle.status,
        oracle.timed_out,
        oracle.stdout,
        oracle.stderr
    );

    let mut command = Command::new(support::dream_bin());
    command
        .args(["erl", "-noshell", "-pz"])
        .arg(&directory)
        .args(["-eval", &eval])
        .env("DREAMVM_OTP_ROOT", otp.root())
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    let dream = support::run_bounded(command, WALL);
    assert!(
        !dream.timed_out && dream.status.success(),
        "DREAM {entry} failed: {:?}, timed out: {}\nstdout:\n{}\nstderr:\n{}",
        dream.status,
        dream.timed_out,
        dream.stdout,
        dream.stderr
    );
    assert_eq!(
        compact(&dream.stdout),
        compact(&oracle.stdout),
        "max_heap_size_flag {entry} differs\nDREAM stderr:\n{}\nC BEAM stderr:\n{}",
        dream.stderr,
        oracle.stderr
    );
}

#[test]
fn process_flag_max_heap_size_matches_otp() {
    compare_entry("process_flags");
}

#[test]
fn spawn_opt_max_heap_size_and_message_queue_data_match_otp() {
    compare_entry("spawn_options");
}

#[test]
fn system_flag_max_heap_size_default_matches_otp() {
    compare_entry("system_flags");
}

#[test]
fn max_heap_size_kill_reasons_match_otp() {
    compare_entry("kill");
}

#[test]
fn message_queue_data_flag_matches_otp() {
    compare_entry("message_queue_data");
}

#[test]
fn max_heap_size_report_shape_matches_otp() {
    compare_entry("report");
}
