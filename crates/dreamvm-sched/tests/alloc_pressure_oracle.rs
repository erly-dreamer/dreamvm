#![cfg(feature = "beam")]

//! Real BEAM live-list survival through allocation-pressure collection.
//!
//! The committed probe builds a complete 20000-cell list. Its minor-collection
//! counters are diagnostics, not a portable cadence golden: OTP's same fixture
//! reports different values in an evaluator and a fresh spawned process.
//! `erl_gc.c` increments GEN_GCS after minor collection and resets it after
//! fullsweep; physical heap and launch state choose those collection points.
//! Exact committed counter increment/reset laws remain in gc_accounting_oracle.
//! The lower alloc_pressure_trigger suite covers the pressure mechanism.

use dreamvm_test_harness::Harness;
use erly_etf::Term;

/// Run `alloc_pressure_probe:run/0` through the scheduler and return
/// `(minor_gcs_before, minor_gcs_after, list_len)`.
fn run_alloc_pressure_probe() -> (i64, i64, i64) {
    let mut harness = Harness::new();
    harness
        .load_fixture("alloc_pressure_probe")
        .expect("alloc_pressure_probe fixture must load cleanly");

    let call_result = harness.run_scheduled("alloc_pressure_probe", "run", &[]);
    let result = dreamvm_etf::owned_to_etf(call_result.expect_ok())
        .expect("project actual selected allocation result");

    match &result {
        Term::Tuple(elems) if elems.len() == 3 => {
            let before = extract_int(&elems[0], "MinorGcsBefore");
            let after = extract_int(&elems[1], "MinorGcsAfter");
            let len = extract_int(&elems[2], "ListLen");
            (before, after, len)
        }
        other => panic!("alloc_pressure_probe:run/0 must return a 3-tuple, got: {other:?}"),
    }
}

fn extract_int(term: &Term, label: &str) -> i64 {
    match term {
        Term::SmallInteger(n) => i64::from(*n),
        Term::Integer(n) => i64::from(*n),
        other => panic!("{label} must be an integer, got: {other:?}"),
    }
}

/// The list is built fully and correctly: 20000 cells survive the collections
/// that run during the build. GC must stay transparent (BEAM-compat): the
/// allocation-pressure trigger does not corrupt or truncate the live list.
#[test]
fn alloc_pressure_probe_builds_full_list() {
    let (_, _, len) = run_alloc_pressure_probe();
    assert_eq!(
        len, 20000,
        "the full 20000-cell list must survive the mid-build collections \
         (GC stays transparent; the trigger does not truncate live data)"
    );
}
