//! Public-MFA differential for subtle `lists` semantics.
//!
//! A committed real `.beam` calls `lists:min/1`, `max/1`, `concat/1`, and
//! `flatten/2` through normal external calls. The same bytecode runs on the
//! pinned C BEAM and DREAM, and the complete result term is compared exactly.

use std::{path::Path, process::Command};

use dreamvm::{CodePath, Vm};
use dreamvm_test_toolchain::OtpInstallation;
use erly_etf::Term;

#[path = "support/selected_value.rs"]
mod selected_value;

fn decode_hex(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2), "ETF hex must have even length");
    (0..hex.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).expect("valid ETF hex byte"))
        .collect()
}

fn otp_result(erl: &Path, fixture_dir: &Path) -> Term {
    let output = Command::new(erl)
        .arg("-noshell")
        // Append the fixture directory so its intentionally shadowing modules
        // (for example `global.beam`) cannot replace OTP's boot modules.
        .arg("-pz")
        .arg(fixture_dir)
        .arg("-eval")
        .arg(
            "Bin = term_to_binary(lists_parity_edges:run()), ".to_owned()
                + "io:format(\"~s~n\", [binary:encode_hex(Bin)]), halt().",
        )
        .output()
        .expect("run pinned OTP lists oracle");
    assert!(
        output.status.success(),
        "pinned OTP lists oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("OTP oracle stdout is UTF-8");
    let hex = stdout.lines().last().expect("OTP oracle emitted ETF hex");
    erly_etf::decode_with_prefix(&decode_hex(hex)).expect("decode OTP lists oracle ETF")
}

#[test]
fn public_lists_edge_semantics_match_pinned_otp() {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    let erl = otp.executable("erl").expect("pinned erl must exist");
    let fixture_dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-fixtures/fixtures");
    let expected = otp_result(&erl, &fixture_dir);

    let mut vm = Vm::new();
    vm.configure_code_path(CodePath::from_dirs(
        otp.ebin_dirs().expect("pinned OTP code path"),
    ));
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("lists_parity_edges"))
        .expect("lists_parity_edges.beam must load");
    let actual = vm
        .run_scheduled("lists_parity_edges", "run", &[])
        .unwrap_or_else(|error| match error {
            dreamvm::VmError::CallError(error) => match *error {
                dreamvm_interp::InterpError::OwnedUncaughtException(exception) => {
                    let (class, _, reason, stack) = exception.into_parts();
                    panic!(
                        "lists_parity_edges:run/0 raised {class:?}, reason={:?}, stack={:?}",
                        dreamvm_etf::owned_to_etf(reason),
                        dreamvm_etf::owned_to_etf(stack)
                    );
                }
                other => panic!("lists_parity_edges:run/0 failed: {other:?}"),
            },
            other => panic!("lists_parity_edges:run/0 failed: {other:?}"),
        });

    assert_eq!(
        selected_value::into_etf(actual),
        expected,
        "public lists MFAs must preserve OTP's exact numeric representatives, \
         exception classes, and improper flatten tail"
    );
}
