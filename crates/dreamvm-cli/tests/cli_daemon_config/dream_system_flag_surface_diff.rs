//! `erlang:system_flag/2` scheduler and allocator flags against the pinned OTP
//! on two schedulers: `multi_scheduling` blocks and their release on exit,
//! `dirty_cpu_schedulers_online` and its scaling with `schedulers_online`,
//! `outstanding_system_requests_limit`, `scheduler_bind_type` with its logged
//! warning, `erts_alloc`, `microstate_accounting` with its statistics, and
//! `badopt` for unknown flags.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use std::time::Duration;

const WALL: Duration = Duration::from_secs(30);
const MODULE: &str = "system_flag_surface";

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
    let directory = support::tempdir("system-flag-surface");
    std::fs::write(
        directory.join(format!("{MODULE}.beam")),
        dreamvm_test_support::fixtures::fixture_bytes(MODULE),
    )
    .expect("stage the committed system_flag_surface fixture");
    let eval = format!("io:format(\"~0p~n\", [{MODULE}:run({entry})]), halt(0).");

    let mut reference = Command::new(otp.executable("erl").expect("pinned erl"));
    reference
        .args(["+S", "2:2", "-noshell", "-boot", "no_dot_erlang", "-pz"])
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
        .args(["erl", "+S", "2:2", "-noshell", "-pz"])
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
        "system_flag_surface {entry} differs\nDREAM stderr:\n{}\nC BEAM stderr:\n{}",
        dream.stderr,
        oracle.stderr
    );
}

#[test]
fn multi_scheduling_blocks_match_otp() {
    compare_entry("multi_scheduling");
}

#[test]
fn dirty_cpu_schedulers_online_matches_otp() {
    compare_entry("dirty_cpu");
}

#[test]
fn outstanding_system_requests_limit_matches_otp() {
    compare_entry("requests_limit");
}

#[test]
fn scheduler_bind_type_matches_otp() {
    compare_entry("bind_type");
}

#[test]
fn erts_alloc_answers_like_an_otp_without_the_allocator() {
    compare_entry("erts_alloc");
}

#[test]
fn microstate_accounting_flags_and_statistics_match_otp() {
    compare_entry("microstate_accounting");
}

#[test]
fn unknown_system_flags_raise_badopt_like_otp() {
    compare_entry("unknown");
}
