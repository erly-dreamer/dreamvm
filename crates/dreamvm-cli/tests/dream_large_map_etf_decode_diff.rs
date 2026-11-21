//! Decode the original million-entry map argument from pinned OTP.
//!
//! Both engines consume the same stock-prepared ETF. This control observes
//! accepted map cardinality, independently of map operation fairness.
#![cfg(unix)]

mod support;

use std::process::Command;

#[test]
fn original_large_map_argument_decodes_from_the_same_valid_etf() {
    let operation = "keys";
    let Some(otp) = support::otp_root() else {
        return;
    };
    let input = support::tempfile("maps-original-input", ".etf", []);
    // Run committed real BEAM bytes on both engines; do not involve either
    // hosted compiler in the observed operation or its original setup.
    let mut script = b"#!/usr/bin/env escript\n%%! +S 1:1 -noshell\n".to_vec();
    script.extend_from_slice(dreamvm_test_fixtures::fixture_bytes("maps_yielding"));
    let script = support::executable_tempfile("maps-yielding", ".escript", script);
    let run = |leg: &str, command: &mut Command| {
        let output = command.output().expect("run bounded real map ETF control");
        assert!(
            output.status.success(),
            "{operation} control failed on {leg}: {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("map control output is UTF-8")
    };
    // OTP prepares the exact original argument and writes its ETF in this
    // leg and validates its original operation. DREAM decodes those exact
    // bytes and observes the resulting map's cardinality. Each leg keeps the
    // original one-minute cap; this does not qualify DREAM's shuffled-input
    // preparation, map operation completion, fairness or throughput.
    let expected = run(
        "the pinned OTP",
        Command::new("timeout")
            .args(["--kill-after=5s", "60s"])
            .arg(support::tool_bin(&otp, "escript"))
            .arg(&script)
            .arg("save")
            .arg(operation)
            .arg(&input),
    );
    assert_eq!(
        expected,
        format!(
            "INPUT_READY={operation}\nRESULT={{{operation},paired_yields,co_scheduled_progress}}\n"
        ),
        "the pinned control must observe target-BIF out/in pairs and progress"
    );
    let actual = run(
        "DREAM",
        Command::new("timeout")
            .args(["--kill-after=5s", "60s"])
            .arg(env!("CARGO_BIN_EXE_dreamvm"))
            .arg("escript")
            .arg(&script)
            .arg("decode_map")
            .arg(operation)
            .arg(&input)
            .env("DREAM_OTP_ROOT", &otp)
            .env("DREAM_SCHEDULERS", "1")
            .env("RUST_LOG", "off"),
    );
    assert_eq!(actual, "DECODED_MAP=1000001\n");
}

fn assert_large_map_yielding_schedule_matches_otp(operation: &str) {
    let Some(otp) = support::otp_root() else {
        return;
    };
    let input = support::tempfile(&format!("maps-schedule-{operation}"), ".etf", []);
    let mut script = b"#!/usr/bin/env escript\n%%! +S 1:1 -noshell\n".to_vec();
    script.extend_from_slice(dreamvm_test_fixtures::fixture_bytes("maps_yielding"));
    let script = support::executable_tempfile("maps-yielding", ".escript", script);
    let run = |leg: &str, command: &mut Command| {
        let output = command.output().expect("run bounded real map ETF control");
        assert!(
            output.status.success(),
            "{operation} control failed on {leg}: {:?}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("map control output is UTF-8")
    };
    let expected = run(
        "the pinned OTP",
        Command::new("timeout")
            .args(["--kill-after=5s", "45s"])
            .arg(support::tool_bin(&otp, "escript"))
            .arg(&script)
            .arg("save")
            .arg(operation)
            .arg(&input),
    );
    assert_eq!(
        expected,
        format!(
            "INPUT_READY={operation}\nRESULT={{{operation},paired_yields,co_scheduled_progress}}\n"
        ),
        "the pinned control must observe target-BIF out/in pairs and progress"
    );
    let actual = run(
        "DREAM",
        Command::new("timeout")
            .args(["--kill-after=5s", "45s"])
            .arg(env!("CARGO_BIN_EXE_dreamvm"))
            .arg("escript")
            .arg(&script)
            .arg("load")
            .arg(operation)
            .arg(&input)
            .env("DREAM_OTP_ROOT", &otp)
            .env("DREAM_SCHEDULERS", "1")
            .env("RUST_LOG", "off"),
    );
    assert_eq!(actual, expected);
}

#[test]
fn large_map_from_keys_yielding_schedule_matches_otp() {
    assert_large_map_yielding_schedule_matches_otp("from_keys");
}

#[test]
fn large_map_from_list_yielding_schedule_matches_otp() {
    assert_large_map_yielding_schedule_matches_otp("from_list");
}

#[test]
fn large_map_keys_yielding_schedule_matches_otp() {
    assert_large_map_yielding_schedule_matches_otp("keys");
}

#[test]
fn large_map_values_yielding_schedule_matches_otp() {
    assert_large_map_yielding_schedule_matches_otp("values");
}
