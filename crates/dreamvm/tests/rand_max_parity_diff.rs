//! Public-MFA differential for max-handler `rand` bit extraction.
//!
//! A committed real `.beam` deterministically enters `uniform_real_s/1`'s
//! refill path for `exsplus`, `exs64`, and `exs1024`, then exercises both
//! normal APIs and a seeded `uniform_s/1` control stream.  The same bytecode
//! runs on pinned C BEAM and DREAM; exact float bits and projected raw states
//! compare both values and generator advancement. A deterministic plug-in
//! also checks handler overrides, next-based fallbacks, and caller roots
//! through GC and a caught handler error. List seeds, exact 128-bit draw
//! streams, dictionary erasure, and ring-algorithm jumps retain their exported
//! state across the same public APIs.

use std::{path::Path, process::Command};

use dreamvm::Vm;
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
        // Append fixtures so intentionally shadowing modules cannot replace
        // OTP's boot modules.
        .arg("-pz")
        .arg(fixture_dir)
        .arg("-eval")
        .arg(
            "Bin = term_to_binary(rand_max_parity:run()), ".to_owned()
                + "io:format(\"~s~n\", [binary:encode_hex(Bin)]), halt().",
        )
        .output()
        .expect("run pinned OTP rand max-handler oracle");
    assert!(
        output.status.success(),
        "pinned OTP rand max-handler oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("OTP oracle stdout is UTF-8");
    let hex = stdout.lines().last().expect("OTP oracle emitted ETF hex");
    erly_etf::decode_with_prefix(&decode_hex(hex)).expect("decode OTP rand oracle ETF")
}

#[test]
fn public_rand_max_handler_semantics_match_pinned_otp() {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    let erl = otp.executable("erl").expect("pinned erl must exist");
    let fixture_dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-fixtures/fixtures");
    let expected = otp_result(&erl, &fixture_dir);

    let mut vm = Vm::new();
    // The fixture calls genuine OTP rand and lists wrapper implementations.
    vm.configure_code_path(dreamvm_code_server::CodePath::from_dirs(vec![
        otp.app_ebin("stdlib").expect("pinned OTP stdlib code path"),
    ]));
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("rand_max_parity"))
        .expect("rand_max_parity.beam must load");
    let actual = vm
        .run_scheduled("rand_max_parity", "run", &[])
        .unwrap_or_else(|error| match error {
            dreamvm::VmError::CallError(error) => match *error {
                dreamvm_interp::InterpError::OwnedUncaughtException(exception) => {
                    let (class, _, reason, stacktrace) = exception.into_parts();
                    panic!(
                        "rand oracle raised {class:?}: reason={:?}, stacktrace={:?}",
                        dreamvm_etf::owned_to_etf(reason),
                        dreamvm_etf::owned_to_etf(stacktrace)
                    );
                }
                error => panic!("rand oracle failed: {error:?}"),
            },
            error => panic!("rand oracle failed: {error:?}"),
        });

    assert_eq!(
        selected_value::into_etf(actual),
        expected,
        "rand algorithms and plug-in callbacks must match pinned OTP state and caller semantics"
    );
}
