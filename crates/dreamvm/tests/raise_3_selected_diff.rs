//! Ordinary `erlang:raise/3` call semantics against the pinned C BEAM.

use std::path::Path;
use std::process::Command;

use dreamvm::Vm;
use dreamvm_code_server::CodePath;
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term as EtfTerm;

#[path = "support/selected_value.rs"]
mod selected_value;

const FIXTURE: &str = "raise_reraise_test";
const MARKER: &str = "DREAM-RAISE-ETF:";

fn decode_hex(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2));
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).expect("ETF hex byte"))
        .collect()
}

fn otp_result(otp: &OtpInstallation) -> EtfTerm {
    let erl = otp.executable("erl").expect("pinned erl executable");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-fixtures/fixtures");
    let eval = format!(
        "Bin = term_to_binary({FIXTURE}:selected_raise_contract()), \
         io:format(\"~s~s~n\", [\"{MARKER}\", binary:encode_hex(Bin)]), \
         halt()."
    );
    let output = Command::new(erl)
        .arg("-noshell")
        .arg("-boot")
        .arg("no_dot_erlang")
        .arg("-pz")
        .arg(fixtures)
        .arg("-eval")
        .arg(eval)
        .output()
        .expect("run pinned OTP oracle");
    assert!(
        output.status.success(),
        "OTP raise oracle failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("OTP output is UTF-8");
    let hex = stdout
        .lines()
        .find_map(|line| line.trim().strip_prefix(MARKER))
        .unwrap_or_else(|| panic!("OTP emitted no marked ETF: {stdout}"));
    let value = dreamvm_etf::binary_to_term(&decode_hex(hex)).expect("decode OTP ETF");
    dreamvm_etf::dream_to_etf(&value).expect("OTP result projects to ETF")
}

#[test]
fn ordinary_raise_3_matches_pinned_otp() {
    let otp = OtpInstallation::discover().expect("pinned OTP installation");
    otp.require_pinned_version().expect("pinned OTP version");
    otp.require_canonical_beam().expect("canonical C BEAM");
    let expected = otp_result(&otp);

    let mut vm = Vm::new();
    vm.configure_code_path(CodePath::from_dirs(
        otp.ebin_dirs().expect("pinned OTP code paths"),
    ));
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("real raise fixture loads");
    let actual = selected_value::into_etf(
        vm.run_scheduled(FIXTURE, "selected_raise_contract", &[])
            .expect("ordinary raise fixture completes"),
    );
    assert_eq!(
        actual, expected,
        "ordinary raise/3 diverged from pinned OTP"
    );
}
