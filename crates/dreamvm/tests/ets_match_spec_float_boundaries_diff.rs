//! Exact compiled ETS float-to-integer results across the signed i64 edge.
#![cfg(unix)]

use dreamvm::{CodePath, Vm};
use dreamvm_test_toolchain::OtpInstallation;
use std::process::Command;

#[path = "support/selected_value.rs"]
mod selected_value;

#[test]
fn compiled_match_spec_float_conversions_match_pinned_otp() {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    // Isolate this module from committed OTP-named fixtures on the code path.
    let scratch = tempfile::tempdir().expect("match-spec oracle scratch directory");
    std::fs::write(
        scratch.path().join("ets_magic_ref_test.beam"),
        dreamvm_test_fixtures::fixture_bytes("ets_magic_ref_test"),
    )
    .expect("copy only the real match-spec conversion fixture");
    // Existing Unix differential tests use timeout(1). Its process-group timeout
    // bounds OTP and descendants well before nextest's 180-second backstop.
    let output = Command::new("timeout")
        .args(["--kill-after=5s", "30s"])
        .arg(otp.executable("erl").unwrap())
        .args(["+S", "2:2", "-noshell", "-pz"]).arg(scratch.path()).arg("-eval")
        .arg("Bin=term_to_binary(ets_magic_ref_test:float_conversions()), io:format(\"~s~n\",[binary:encode_hex(Bin)]), halt().")
        .current_dir(scratch.path())
        .output().expect("run bounded pinned OTP match-spec conversion fixture");
    assert!(
        output.status.success(),
        "OTP match-spec conversion oracle failed: {}",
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
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("ets_magic_ref_test"))
        .expect("real match-spec conversion fixture loads");
    let actual = vm
        .run_scheduled("ets_magic_ref_test", "float_conversions", &[])
        .expect("all match-spec conversions complete normally");
    assert_eq!(
        selected_value::into_etf(actual),
        expected,
        "compiled match specs must return exact bignums at positive 2^63"
    );
}
