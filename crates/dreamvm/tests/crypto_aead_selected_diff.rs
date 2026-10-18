//! Public `crypto.beam` behavior on the same committed bytecode in DREAM and
//! pinned OTP 29.0.5. The fixture covers reusable GCM resources, truncated
//! ChaCha20-Poly1305 tags, direct data boundaries, and AES feedback modes.

use std::{path::Path, process::Command};

use dreamvm::Vm;
use dreamvm_code_server::CodePath;
use dreamvm_test_toolchain::OtpInstallation;

#[path = "support/selected_value.rs"]
mod selected_value;

const FIXTURE: &str = "crypto_aead_selected";
const MARKER: &str = "DREAM-AEAD-ETF:";

fn decode_hex(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2), "OTP ETF hex has even length");
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).expect("OTP ETF hex byte"))
        .collect()
}

#[test]
fn stateful_gcm_and_short_chacha_tags_match_pinned_otp() {
    compare_entry("run");
}

#[test]
fn direct_crypto_data_boundaries_and_errors_match_pinned_otp() {
    compare_entry("direct_data");
}

#[test]
fn feedback_cipher_modes_match_pinned_otp() {
    compare_entry("feedback_modes");
}

fn compare_entry(entry: &str) {
    let otp = OtpInstallation::discover().expect("pinned OTP installation");
    otp.require_pinned_version().expect("workspace OTP pin");
    otp.require_canonical_beam().expect("canonical C BEAM");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-fixtures/fixtures");
    let eval = format!(
        "Bin = term_to_binary({FIXTURE}:{entry}()), \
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
        .expect("run pinned crypto oracle");
    assert!(
        output.status.success(),
        "pinned OTP crypto oracle failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("OTP oracle stdout is UTF-8");
    let hex = stdout
        .lines()
        .find_map(|line| line.trim().strip_prefix(MARKER))
        .unwrap_or_else(|| panic!("OTP emitted no marked AEAD ETF: {stdout}"));
    let expected = erly_etf::decode_with_prefix(&decode_hex(hex)).expect("decode OTP AEAD ETF");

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
        .expect("committed crypto fixture loads");
    let actual = selected_value::into_etf(
        vm.run_scheduled(FIXTURE, entry, &[])
            .expect("crypto fixture completes on DREAM"),
    );
    assert_eq!(actual, expected, "selected crypto diverged from pinned OTP");
}
