//! Real-BEAM differential for compound-key hashing during large map iteration.

use std::process::Command;

use dreamvm_test_harness::{Harness, parse_term_notation};
use erly_etf::Term;

const FIXTURE: &str = "map_large_iteration";

fn run_pinned_otp(function: &str) -> Term {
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
         io:format(\"~0p~n\", [map_large_iteration:{}()]), halt().",
        fixture_stem.display(),
        function,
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
    parse_term_notation(notation.trim()).unwrap_or_else(|error| {
        panic!("cannot parse OTP map iteration result {notation:?}: {error}")
    })
}

#[test]
fn selected_maps_large_compound_hash_matches_pinned_otp() {
    let expected = run_pinned_otp("compound_hash_iteration");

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

/// A manual diagnostic, not a parity assertion. Both records retain raw
/// invoices, primitive results, continuation tails and full drained rows.
/// The fixture checks complete values outside its measured regions.
#[test]
#[ignore = "manual iterator batching and public-reduction diagnosis"]
fn inspect_real_map_iterator_receipts() {
    let otp = run_pinned_otp("iterator_receipts");
    eprintln!("PINNED_OTP_29_0_5_ITERATOR_RECEIPTS {otp:?}");

    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("load iterator receipt fixture");
    let selected = harness
        .run_scheduled_etf(FIXTURE, "iterator_receipts", &[])
        .expect_ok();
    let selected = dreamvm_etf::owned_to_etf(selected)
        .expect("iterator receipt result must have a portable ETF form");
    eprintln!("DREAM_ITERATOR_RECEIPTS {selected:?}");
}
