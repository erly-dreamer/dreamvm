//! Differential for remote monitor targets while the local node is unnamed.
//!
//! The committed real `.beam` constructs a deterministic external pid from
//! ETF, monitors it, and separately probes the `{Name, RemoteNode}` form. The
//! same bytecode runs on pinned C BEAM and DREAM.

use std::{path::Path, process::Command};

use dreamvm::Vm;
use dreamvm_term::Term;
use dreamvm_test_toolchain::OtpInstallation;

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
        .arg("-pz")
        .arg(fixture_dir)
        .arg("-eval")
        .arg(
            "Bin = term_to_binary(remote_monitor_unnamed:run()), ".to_owned()
                + "io:format(\"~s~n\", [binary:encode_hex(Bin)]), halt().",
        )
        .output()
        .expect("run pinned OTP remote-monitor oracle");
    assert!(
        output.status.success(),
        "pinned OTP remote-monitor oracle failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("OTP oracle stdout is UTF-8");
    let hex = stdout
        .lines()
        .last()
        .expect("OTP remote-monitor oracle emitted ETF hex");
    dreamvm_etf::binary_to_term(&decode_hex(hex)).expect("decode OTP remote-monitor oracle ETF")
}

#[test]
fn remote_monitor_semantics_on_unnamed_node_match_pinned_otp() {
    let otp = OtpInstallation::discover().expect("pinned OTP must be installed");
    let erl = otp.executable("erl").expect("pinned erl must exist");
    let fixture_dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../dreamvm-test-fixtures/fixtures");
    let expected = otp_result(&erl, &fixture_dir);

    let mut vm = Vm::new();
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
        "remote_monitor_unnamed",
    ))
    .expect("remote_monitor_unnamed.beam must load");
    let actual = vm
        .run_scheduled("remote_monitor_unnamed", "run", &[])
        .expect("remote_monitor_unnamed:run/0 must complete on DREAM");

    assert_eq!(
        selected_value::into_etf(actual),
        dreamvm_etf::dream_to_etf(&expected).expect("OTP result projects to ETF"),
        "external-pid and named remote monitors must preserve OTP's distinct unnamed-node semantics"
    );
}
