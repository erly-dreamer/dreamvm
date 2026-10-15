//! Real-bytecode seq/2,3 results at physical immediate and i64 boundaries.
use std::path::Path;
use std::process::Command;
use dreamvm::{CodePath, Vm};
use dreamvm_test_toolchain::OtpInstallation;

#[path = "support/selected_value.rs"]
mod selected_value;

#[test]
fn sequence_bignums_inside_i64_match_pinned_otp() {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-fixtures/fixtures");
    let output = Command::new(otp.executable("erl").unwrap())
        .arg("-noshell").arg("-pz").arg(&fixtures).arg("-eval")
        .arg("Bin=term_to_binary(lists_sequence_boundaries:run()), io:format(\"~s~n\",[binary:encode_hex(Bin)]), halt().")
        .output().expect("run pinned OTP sequence boundary fixture");
    assert!(output.status.success(), "OTP sequence boundary oracle failed: {}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8(output.stdout).unwrap();
    let hex = stdout.lines().last().expect("OTP returned complete ETF");
    assert!(hex.len().is_multiple_of(2));
    let bytes = (0..hex.len()).step_by(2).map(|index| u8::from_str_radix(&hex[index..index+2],16).unwrap()).collect::<Vec<_>>();
    let expected = erly_etf::decode_with_prefix(&bytes).expect("complete OTP ETF result");
    let mut vm = Vm::new();
    vm.configure_code_path(CodePath::from_dirs(otp.ebin_dirs().unwrap()));
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("lists_sequence_boundaries")).expect("real sequence boundary fixture loads");
    let actual = vm.run_scheduled("lists_sequence_boundaries", "run", &[]).expect("all sequence boundaries complete normally");
    assert_eq!(selected_value::into_etf(actual), expected, "seq must build bignums outside physical fixnums even when they fit i64");
}
