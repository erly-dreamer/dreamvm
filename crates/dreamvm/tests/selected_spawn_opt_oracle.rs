//! Pinned OTP differential for local erlang:spawn_opt/4 admission.

#![cfg(feature = "term-heap-kernel-migration")]

use std::path::Path;
use std::process::Command;

use dreamvm::Vm;
use dreamvm_atom_table::AtomTable;
use dreamvm_test_toolchain::OtpInstallation;

const MODULE: &str = "selected_spawn_opt_oracle";
const MARKER: &str = "DREAM-SPAWN-ETF:";

fn decode_hex(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2));
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).expect("OTP ETF hex byte"))
        .collect()
}

#[test]
fn local_spawn_opt_matches_pinned_otp() {
    let otp = OtpInstallation::discover().expect("pinned OTP installation");
    otp.require_pinned_version().expect("workspace OTP pin");
    otp.require_canonical_beam().expect("canonical C BEAM");

    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-fixtures/fixtures");
    let eval = format!(
        "Bin = term_to_binary({MODULE}:run()), \
         io:format(\"~s~s~n\", [\"{MARKER}\",binary:encode_hex(Bin)]), halt()."
    );
    let output = Command::new(otp.executable("erl").expect("pinned erl executable"))
        .arg("-noshell")
        .arg("-boot")
        .arg("no_dot_erlang")
        .arg("-pz")
        .arg(fixtures)
        .arg("-eval")
        .arg(eval)
        .output()
        .expect("run pinned OTP spawn oracle");
    assert!(
        output.status.success(),
        "pinned OTP spawn oracle failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("OTP output is UTF-8");
    let hex = stdout
        .lines()
        .find_map(|line| line.trim().strip_prefix(MARKER))
        .unwrap_or_else(|| panic!("OTP emitted no marked ETF: {stdout}"));
    let expected = erly_etf::decode_with_prefix(&decode_hex(hex)).expect("decode OTP spawn ETF");

    let mut vm = Vm::new();
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(MODULE))
        .expect("load committed spawn oracle");
    let actual = vm
        .run_scheduled(MODULE, "run", &[])
        .expect("run ordinary spawn oracle bytecode");
    let actual = dreamvm_etf::owned_to_etf(actual).expect("portable spawn oracle result");

    let atoms = AtomTable::default();
    let actual = dreamvm_etf::etf_to_dream(&actual, &atoms).expect("decode DREAM result");
    let expected = dreamvm_etf::etf_to_dream(&expected, &atoms).expect("decode OTP result");
    assert_eq!(actual, expected, "local spawn_opt/4 diverged");
}
