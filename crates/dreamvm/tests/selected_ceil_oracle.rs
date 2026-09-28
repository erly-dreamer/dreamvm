//! Real-BEAM differential for the selected `erlang:ceil/1` BIF.
//!
//! The same committed module receives the same numeric and badarg operands on
//! pinned OTP and DREAM. OTP supplies the input ETF and expected result, so
//! integer tag choices on the wire cannot change the operands under test.

#![cfg(feature = "term-heap-kernel-migration")]

use std::path::Path;
use std::process::Command;

use dreamvm::Vm;
use dreamvm_atom_table::AtomTable;
use erly_etf::Term as EtfTerm;

fn decode_hex(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2), "ETF hex must have even length");
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).expect("valid ETF hex byte"))
        .collect()
}

fn otp_case(erl: &Path, fixture_dir: &Path) -> (EtfTerm, EtfTerm) {
    let output = Command::new(erl)
        // The fixture corpus includes OTP module names such as global.
        // Append it after OTP's own code path so kernel boot stays intact.
        .args(["-noshell", "-pz"])
        .arg(fixture_dir)
        .arg("-eval")
        .arg(
            "Args = {42, 1 bsl 100, 1.2, -1.2, 9223372036854775808.0, nonnumeric}, "
                .to_owned()
                + "Result = selected_ceil_oracle:run(Args), "
                + "io:format(\"~s~n\", [binary:encode_hex(term_to_binary({Args, Result}))]), halt().",
        )
        .output()
        .expect("run pinned OTP ceil oracle");
    assert!(
        output.status.success(),
        "pinned OTP ceil oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("OTP ceil output is UTF-8");
    let hex = stdout.lines().last().expect("OTP emitted ETF hex");
    let term = erly_etf::decode_with_prefix(&decode_hex(hex)).expect("decode OTP ceil ETF");
    let EtfTerm::Tuple(fields) = &term else {
        panic!("OTP ceil oracle must return input and output: {term:?}");
    };
    assert_eq!(fields.len(), 2);
    (fields[0].clone(), fields[1].clone())
}

#[test]
fn selected_ceil_matches_pinned_otp_for_integer_float_big_and_badarg() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP must be installed for ceil differential");
    otp.require_pinned_version()
        .expect("ceil differential uses the workspace OTP pin");
    let erl = otp.executable("erl").expect("pinned erl must exist");
    let fixture_dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-fixtures/fixtures");
    let (input, expected) = otp_case(&erl, &fixture_dir);

    let mut vm = Vm::new();
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("selected_ceil_oracle"))
        .expect("load committed ceil fixture");
    let actual = vm
        .run_scheduled_etf("selected_ceil_oracle", "run", &[input])
        .expect("execute selected ceil fixture");
    let actual = dreamvm_etf::owned_to_etf(actual).expect("portable selected ceil result");

    // ETF equality distinguishes integer wire tags. Decode only at the
    // assertion boundary to compare exact Erlang values, including rejecting
    // a float in place of an equal integer.
    let atoms = AtomTable::default();
    let actual_value = dreamvm_etf::etf_to_dream(&actual, &atoms).expect("decode DREAM result");
    let expected_value = dreamvm_etf::etf_to_dream(&expected, &atoms).expect("decode OTP result");
    assert_eq!(
        actual_value, expected_value,
        "ceil/1 diverged from pinned OTP"
    );
}
