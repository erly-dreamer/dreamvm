//! Standalone entry termination preserves the requested node halt status.

#[allow(unused_imports)]
use crate::support;

use std::process::Command;
use std::time::Duration;

fn compare_halt(function: &str, status: i32) {
    let otp = support::otp_root().expect("pinned OTP is required for halt status");
    let fixture = dreamvm_test_support::fixtures::fixture_path("standalone_entry_status");
    let code = support::tempdir("standalone-halt");
    std::fs::copy(&fixture, code.join("standalone_entry_status.beam"))
        .expect("stage only the original entry fixture");
    let mut stock = Command::new(otp.join("bin/erl"));
    stock
        .args(["-noshell", "-pa"])
        .arg(&*code)
        .args(["-s", "standalone_entry_status", function]);
    let stock = support::run_bounded(stock, Duration::from_secs(10));
    assert!(!stock.timed_out, "OTP halt timed out: {}", stock.combined());
    assert_eq!(stock.code(), status, "{}", stock.combined());
    assert_eq!(stock.stdout.trim(), "before_halt");

    let mut dream = Command::new(env!("CARGO_BIN_EXE_dreamvm"));
    dream
        .arg("run")
        .arg(fixture)
        .arg(format!("standalone_entry_status:{function}/0"))
        .env("DREAMVM_OTP_ROOT", otp)
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    let dream = support::run_bounded(dream, Duration::from_secs(10));
    assert!(
        !dream.timed_out,
        "DREAM halt timed out: {}",
        dream.combined()
    );
    assert_eq!(dream.code(), stock.code(), "{}", dream.combined());
    assert_eq!(
        dream.stdout.replace("\r\n", "\n"),
        stock.stdout.replace("\r\n", "\n")
    );
    assert!(dream.stderr.is_empty(), "{}", dream.stderr);
}

#[test]
fn standalone_default_halt_matches_otp() {
    compare_halt("halt_default", 0);
}

#[test]
fn standalone_zero_halt_matches_otp() {
    compare_halt("halt_zero", 0);
}

#[test]
fn standalone_nonzero_halt_matches_otp() {
    compare_halt("halt_nonzero", 17);
}

#[test]
fn standalone_integer_process_exit_is_not_a_halt_status() {
    let otp = support::otp_root().expect("pinned OTP is required for exit status");
    let fixture = dreamvm_test_support::fixtures::fixture_path("standalone_entry_status");
    let code = support::tempdir("standalone-exit");
    std::fs::copy(&fixture, code.join("standalone_entry_status.beam"))
        .expect("stage only the original entry fixture");
    let mut stock = Command::new(otp.join("bin/erl"));
    stock
        .args(["-noshell", "-pa"])
        .arg(&*code)
        .args(["-s", "standalone_entry_status", "integer_exit"])
        .current_dir(&*code);
    let stock = support::run_bounded(stock, Duration::from_secs(10));
    assert!(!stock.timed_out, "{}", stock.combined());
    assert_eq!(stock.code(), 1, "{}", stock.combined());

    let mut command = Command::new(env!("CARGO_BIN_EXE_dreamvm"));
    command
        .arg("run")
        .arg(dreamvm_test_support::fixtures::fixture_path(
            "standalone_entry_status",
        ))
        .arg("standalone_entry_status:integer_exit/0")
        .env("DREAMVM_LOG", "off")
        .env("RUST_LOG", "off");
    let result = support::run_bounded(command, Duration::from_secs(10));
    assert!(!result.timed_out, "{}", result.combined());
    assert_eq!(
        result.code(),
        stock.code(),
        "ordinary exit must remain an exception"
    );
    assert!(!result.stderr.is_empty());
}
