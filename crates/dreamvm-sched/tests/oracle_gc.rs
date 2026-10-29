#![cfg(feature = "beam")]

//! Differential oracle test for the GC trigger in `dreamvm-sched`.
//!
//! Loads the committed oracle TOML from
//! `tests/oracles/gc_stress_oracle.toml`, iterates each entry, runs the
//! `gc_stress` fixture via `dreamvm_test_harness::Harness`, and asserts
//! DREAM's output matches the OTP-verified expected value.
//!
//! The real arithmetic fixture runs through the ordinary selected heap,
//! interpreter and scheduler. Its results must match the pinned OTP oracle.
//! Collection follows the process heap's actual allocation policy; these
//! immediate arithmetic cases do not claim to force collection. The selected
//! live-GC fixtures separately prove rooted values across collection.
//!
//! # Oracle curation policy
//!
//! The oracle file (`tests/oracles/gc_stress_oracle.toml`) is curated and
//! verified manually against the `mise.toml`-pinned OTP (29.0.5, matching the
//! file's `[provenance]` block).  This test does NOT regenerate the file; per
//! ADR 0008, regeneration happens only via `cargo xtask gen-gc-oracle` when
//! the OTP version is bumped.

use dreamvm_etf::owned_to_etf;
use dreamvm_test_harness::Term;
use dreamvm_test_harness::{CallResult, OracleEntry, assert_matches_oracle, load_oracle};

// ---------------------------------------------------------------------------
// Oracle helpers
// ---------------------------------------------------------------------------

fn integer(value: i64) -> Term {
    if let Ok(value) = u8::try_from(value) {
        Term::SmallInteger(value)
    } else if let Ok(value) = i32::try_from(value) {
        Term::Integer(value)
    } else {
        let mut digits = value.unsigned_abs().to_le_bytes().to_vec();
        while digits.last() == Some(&0) {
            digits.pop();
        }
        Term::BigInt(erly_etf::BigInt {
            sign: if value < 0 {
                erly_etf::Sign::Negative
            } else {
                erly_etf::Sign::Positive
            },
            digits,
        })
    }
}

/// Parse an arg string as a `Term` integer.
///
/// The gc_stress oracle entries carry integer-only args.
fn parse_arg(s: &str) -> Term {
    s.trim().parse::<i64>().map(integer).unwrap_or_else(|_| {
        panic!(
            "oracle arg {:?} is not a valid integer -- gc_stress oracle uses integer args only",
            s
        )
    })
}

// ---------------------------------------------------------------------------
// Oracle test: assert every entry matches DREAM's output
// ---------------------------------------------------------------------------

/// Assert every entry in `gc_stress_oracle.toml` holds against DREAM's VM.
///
/// For each entry: load the `gc_stress` fixture, call `run/2` with the
/// oracle's integer arguments, and assert the result via
/// `assert_matches_oracle`.  The harness uses the full VM stack
/// (loader -> IR -> interp -> sched) with the selected process heap.
#[test]
fn gc_stress_oracle_matches_dream() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/gc_stress_oracle.toml"
    );

    let oracle = load_oracle(oracle_path)
        .unwrap_or_else(|e| panic!("failed to load gc_stress oracle from {oracle_path}: {e}"));

    assert!(
        !oracle.entries.is_empty(),
        "gc_stress_oracle.toml has no entries"
    );

    let mut harness = dreamvm_test_harness::Harness::new();
    harness
        .load_fixture("gc_stress")
        .expect("gc_stress fixture must load cleanly");

    let mut dispatched = 0usize;
    for entry in &oracle.entries {
        // Parse args: all integer literals.
        let args: Vec<Term> = entry.args.iter().map(|s| parse_arg(s)).collect();

        let call_result: CallResult = harness.call("gc_stress", "run", &args);

        let entry = OracleEntry {
            name: entry.name.clone(),
            args: entry.args.clone(),
            expected_value: entry.expected_value.clone(),
            expected_exception: entry.expected_exception.clone(),
            expected_reason: None,
        };

        assert_matches_oracle(call_result, &entry);
        dispatched += 1;
    }

    assert_eq!(
        dispatched,
        oracle.entries.len(),
        "every gc_stress_oracle.toml entry must be dispatched"
    );
}

// ---------------------------------------------------------------------------
// Unit test: GC minor collection is observable (no corruption)
// ---------------------------------------------------------------------------

/// Verify the real arithmetic fixture returns the pinned OTP result.
#[test]
fn gc_stress_run_10_returns_195() {
    let mut harness = dreamvm_test_harness::Harness::new();
    harness
        .load_fixture("gc_stress")
        .expect("gc_stress fixture must load cleanly");

    let result = harness.call("gc_stress", "run", &[integer(10i64), integer(0i64)]);
    result.expect_value(integer(195i64));
}

/// Verify the longer arithmetic case retains the pinned OTP result.
#[test]
fn gc_stress_run_500_returns_377250() {
    let mut harness = dreamvm_test_harness::Harness::new();
    harness
        .load_fixture("gc_stress")
        .expect("gc_stress fixture must load cleanly");

    let result = harness.call("gc_stress", "run", &[integer(500i64), integer(0i64)]);
    result.expect_value(integer(377_250i64));
}

// ---------------------------------------------------------------------------
// Regression: y_stack latent-slot truncation at GC does not corrupt state
// ---------------------------------------------------------------------------

/// Verify the real try-frame fixture retains its Y slots and caught result
/// under the ordinary selected execution and heap path.
#[test]
fn gc_truncate_y_stack_latent_slots_does_not_corrupt_try_catch() {
    let mut harness = dreamvm_test_harness::Harness::new();
    harness
        .load_fixture("try_catch_test")
        .expect("try_catch_test fixture must load cleanly");

    // safe_divide(10, 2) -> {ok, 5}
    let result = harness.call(
        "try_catch_test",
        "safe_divide",
        &[integer(10i64), integer(2i64)],
    );
    // Assert {ok, 5}.  If y_stack truncation corrupts the Y-register frame,
    // the result will be wrong or the process will fault before reaching here.
    let value = owned_to_etf(result.expect_ok()).expect("portable caught result");
    match &value {
        Term::Tuple(elems) if elems.len() == 2 => {
            match &elems[0] {
                Term::Atom(a) => assert_eq!(
                    a.as_str(),
                    "ok",
                    "y_stack truncation: first element must be 'ok'"
                ),
                other => panic!("y_stack truncation: expected 'ok' atom, got {other:?}"),
            }
            assert_eq!(
                elems[1],
                integer(5i64),
                "y_stack truncation: 10 div 2 must be 5"
            );
        }
        other => panic!("y_stack truncation: expected {{ok, 5}}, got {other:?}"),
    }
}
