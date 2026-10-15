//! Real-bytecode seq/2,3 results at physical immediate and i64 boundaries.
#![cfg(unix)]

use dreamvm::{CodePath, Vm};
use dreamvm_test_toolchain::OtpInstallation;
use std::process::Command;

#[path = "support/selected_value.rs"]
mod selected_value;

#[test]
fn sequence_bignums_inside_i64_match_pinned_otp() {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    // Isolate this module from committed OTP-named fixtures on the code path.
    let scratch = tempfile::tempdir().expect("sequence oracle scratch directory");
    std::fs::write(
        scratch.path().join("lists_sequence_boundaries.beam"),
        dreamvm_test_fixtures::fixture_bytes("lists_sequence_boundaries"),
    )
    .expect("copy only the real sequence boundary fixture");
    // Existing Unix differential tests use timeout(1). Its process-group timeout
    // bounds OTP and descendants well before nextest's 180-second backstop.
    let output = Command::new("timeout")
        .args(["--kill-after=5s", "30s"])
        .arg(otp.executable("erl").unwrap())
        .args(["+S", "2:2", "-noshell", "-pz"]).arg(scratch.path()).arg("-eval")
        .arg("Bin=term_to_binary(lists_sequence_boundaries:run()), io:format(\"~s~n\",[binary:encode_hex(Bin)]), halt().")
        .current_dir(scratch.path())
        .output().expect("run bounded pinned OTP sequence boundary fixture");
    assert!(
        output.status.success(),
        "OTP sequence boundary oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let hex = stdout.lines().last().expect("OTP returned complete ETF");
    assert!(hex.len().is_multiple_of(2));
    let bytes = (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
        .collect::<Vec<_>>();
    let expected = erly_etf::decode_with_prefix(&bytes).expect("complete OTP ETF result");
    let mut vm = Vm::new();
    vm.configure_code_path(CodePath::from_dirs(otp.ebin_dirs().unwrap()));
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
        "lists_sequence_boundaries",
    ))
    .expect("real sequence boundary fixture loads");
    let actual = vm
        .run_scheduled("lists_sequence_boundaries", "run", &[])
        .expect("all sequence boundaries complete normally");
    assert_eq!(
        selected_value::into_etf(actual),
        expected,
        "seq must build bignums outside physical fixnums even when they fit i64"
    );
}
