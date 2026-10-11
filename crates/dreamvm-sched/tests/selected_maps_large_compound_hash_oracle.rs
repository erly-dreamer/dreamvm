//! Real-BEAM differential for compound-key hashing during large map iteration.

use std::process::Command;

use dreamvm_test_harness::{Harness, parse_etf_term_notation};
use erly_etf::Term;

const FIXTURE: &str = "map_large_iteration";

fn run_pinned_otp() -> Term {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("the mise-pinned OTP installation is required for this differential test")
        .root()
        .to_path_buf();
    let erl = otp.join("bin/erl");
    assert!(
        erl.is_file(),
        "the pinned OTP erl executable is missing at {}",
        erl.display()
    );
    let fixture_stem = dreamvm_test_fixtures::fixture_path(FIXTURE).with_extension("");
    let eval = format!(
        "{{module,map_large_iteration}} = code:load_abs(\"{}\"), \
         io:format(\"~0p~n\", [map_large_iteration:compound_hash_iteration()]), halt().",
        fixture_stem.display(),
    );
    let output = Command::new(erl)
        .args(["-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run pinned OTP map iteration oracle");
    assert!(
        output.status.success(),
        "OTP map iteration oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    let notation = String::from_utf8(output.stdout).expect("OTP output is UTF-8");
    parse_etf_term_notation(notation.trim()).unwrap_or_else(|error| {
        panic!("cannot parse OTP compound iteration result {notation:?}: {error}")
    })
}

#[test]
fn selected_maps_large_compound_hash_matches_pinned_otp() {
    let expected = run_pinned_otp();

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("load map_large_iteration fixture");
    let selected = harness
        .run_scheduled_etf(FIXTURE, "compound_hash_iteration", &[])
        .expect_ok();
    let selected = dreamvm_etf::owned_to_etf(selected)
        .expect("compound iteration result must have a portable ETF form");

    assert_eq!(
        selected, expected,
        "compound map iteration diverged from OTP"
    );
}
