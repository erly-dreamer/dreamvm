//! Public PBKDF2 NIF errors through the same committed BEAM fixture on DREAM
//! and pinned OTP 29.0.5, including the dirty CPU completion path.

#![cfg(feature = "term-heap-kernel-migration")]

use std::{path::Path, process::Command};

use dreamvm::Vm;
use dreamvm_code_server::CodePath;
use dreamvm_test_toolchain::OtpInstallation;

#[path = "support/selected_value.rs"]
mod selected_value;

const FIXTURE: &str = "crypto_pbkdf2_errors";
const MARKER: &str = "DREAM-PBKDF2-ETF:";

fn decode_hex(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2), "OTP ETF hex has even length");
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).expect("OTP ETF hex byte"))
        .collect()
}

#[test]
fn pbkdf2_structured_errors_match_pinned_otp() {
    let otp = OtpInstallation::discover().expect("pinned OTP installation");
    otp.require_pinned_version().expect("workspace OTP pin");
    otp.require_canonical_beam().expect("canonical C BEAM");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-fixtures/fixtures");
    let eval = format!(
        "Bin = term_to_binary({FIXTURE}:run()), \
         io:format(\"~s~s~n\", [\"{MARKER}\",binary:encode_hex(Bin)]), halt()."
    );
    let output = Command::new(otp.executable("erl").expect("pinned erl executable"))
        .arg("-noshell")
        .arg("-boot")
        .arg("no_dot_erlang")
        .arg("-pz")
        .arg(&fixtures)
        .arg("-eval")
        .arg(eval)
        .output()
        .expect("run pinned PBKDF2 oracle");
    assert!(
        output.status.success(),
        "pinned OTP PBKDF2 oracle failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("OTP oracle stdout is UTF-8");
    let hex = stdout
        .lines()
        .find_map(|line| line.trim().strip_prefix(MARKER))
        .unwrap_or_else(|| panic!("OTP emitted no marked PBKDF2 ETF: {stdout}"));
    let expected = erly_etf::decode_with_prefix(&decode_hex(hex)).expect("decode OTP PBKDF2 ETF");

    let mut vm = Vm::new();
    let ebins = otp.ebin_dirs().expect("pinned OTP code paths");
    vm.configure_code_path(CodePath::from_dirs(ebins.clone()));
    let crypto_beam = ebins
        .iter()
        .map(|ebin| ebin.join("crypto.beam"))
        .find(|candidate| candidate.is_file())
        .expect("pinned OTP crypto.beam");
    vm.load(&crypto_beam).expect("pinned crypto.beam loads");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(FIXTURE))
        .expect("committed PBKDF2 fixture loads");
    let actual = selected_value::into_etf(
        vm.run_scheduled(FIXTURE, "run", &[])
            .expect("PBKDF2 fixture completes on DREAM"),
    );
    assert_eq!(actual, expected, "selected PBKDF2 diverged from pinned OTP");
}
