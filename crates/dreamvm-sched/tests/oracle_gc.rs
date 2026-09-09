//! Differential oracle test for the GC trigger in `dreamvm-sched`.
//!
//! Loads the committed oracle TOML from
//! `tests/oracles/gc_stress_oracle.toml`, iterates each entry, runs the
//! `gc_stress` fixture via `dreamvm_test_harness::Harness`, and asserts
//! DREAM's output matches the OTP-verified expected value.
//!
//! # What this tests
//!
//! The gc_stress.beam fixture (gc_stress:run/2) runs a 500-iteration
//! integer-arithmetic accumulator. At each scheduler slot boundary, live
//! register values are pushed to the process heap and `gc_minor` is called
//! with the current registers as roots. Dead terms (register values from
//! before the call that are no longer live) are collected. The test
//! verifies that GC does not corrupt the interpreter's term values: the
//! final return value must match the C BEAM oracle exactly.
//!
//! # GC observable activity
//!
//! Each `run_one` slot:
//!   1. Live registers (`X[0]=N`, `X[1]=Acc`) are pushed to young gen.
//!   2. `gc_minor` runs with the return value as the root set.
//!   3. The input arguments (now dead) are collected; the return value
//!      survives in old gen.
//!
//! Over 4 oracle entries (N = 0, 1, 10, 500) the GC exercises minor
//! collection on each call.  Major GC escalation (counter saturation) is
//! tested at the unit level in `dreamvm-gc`'s own test suite under
//! `minor_gc_escalates_to_major_when_counter_saturates`.
//!
//! # Oracle curation policy
//!
//! The oracle file (`tests/oracles/gc_stress_oracle.toml`) is curated and
//! verified manually against the `mise.toml`-pinned OTP (29.0.5, matching the
//! file's `[provenance]` block).  This test does NOT regenerate the file; per
//! ADR 0008, regeneration happens only via `cargo xtask gen-gc-oracle` when
//! the OTP version is bumped.

use dreamvm_term::{ReprView, Term};
use dreamvm_test_harness::{CallResult, OracleEntry, assert_matches_oracle, load_oracle};

// ---------------------------------------------------------------------------
// Oracle helpers
// ---------------------------------------------------------------------------

/// Parse an arg string as a `Term` integer.
///
/// The gc_stress oracle entries carry integer-only args.
fn parse_arg(s: &str) -> Term {
    s.trim().parse::<i64>().map(Term::from).unwrap_or_else(|_| {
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
/// (loader -> IR -> interp -> sched) including the slot-boundary GC trigger
/// added in D2.
#[test]
fn gc_stress_oracle_matches_dream() {
    let oracle_path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/oracles/gc_stress_oracle.toml"
    );

    let oracle = load_oracle(oracle_path)
        .unwrap_or_else(|e| panic!("failed to load gc_stress oracle from {oracle_path}: {e}"));

    let mut harness = dreamvm_test_harness::Harness::new();
    harness
        .load_fixture("gc_stress")
        .expect("gc_stress fixture must load cleanly");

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
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        assert_matches_oracle(&call_result, &entry);
        #[cfg(feature = "term-heap-kernel-migration")]
        assert_matches_oracle(call_result, &entry);
    }
}

// ---------------------------------------------------------------------------
// Unit test: GC minor collection is observable (no corruption)
// ---------------------------------------------------------------------------

/// Verify that `gc_stress:run(10, 0)` returns 195 (the OTP canonical value)
/// even after the scheduler's slot-boundary GC has pushed register contents
/// to the heap and collected dead terms.
///
/// This is the simplest direct correctness assertion -- no oracle file needed.
/// It pins the gc_stress result so a regression in the GC trigger would cause
/// a visible failure here before even reaching the full oracle test.
#[test]
fn gc_stress_run_10_returns_195() {
    let mut harness = dreamvm_test_harness::Harness::new();
    harness
        .load_fixture("gc_stress")
        .expect("gc_stress fixture must load cleanly");

    let result = harness.call("gc_stress", "run", &[Term::from(10i64), Term::from(0i64)]);
    result.expect_value(Term::from(195i64));
}

/// Verify `gc_stress:run(500, 0)` returns 377250 -- the full 500-iteration
/// workload that triggers minor GC on slot-boundary collection.
#[test]
fn gc_stress_run_500_returns_377250() {
    let mut harness = dreamvm_test_harness::Harness::new();
    harness
        .load_fixture("gc_stress")
        .expect("gc_stress fixture must load cleanly");

    let result = harness.call("gc_stress", "run", &[Term::from(500i64), Term::from(0i64)]);
    result.expect_value(Term::from(377_250i64));
}

// ---------------------------------------------------------------------------
// Regression: y_stack latent-slot truncation at GC does not corrupt state
// ---------------------------------------------------------------------------

/// Verify that the slot-boundary GC's y_stack truncation does not corrupt
/// a process that allocates Y registers under a try frame and then catches.
///
/// `try_catch_test:safe_divide/2` allocates Y slots, enters a try frame,
/// and on success returns the quotient.  The process runs across multiple
/// scheduler slots (slot-boundary GC fires at least once), so the truncation
/// path -- which drops `y_stack[y_gc_extent..]` after GC runs -- is live.
/// Correct truncation produces the right answer; a bad truncation either
/// corrupts the return value or panics on a Y-register bounds check.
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
        &[Term::from(10i64), Term::from(2i64)],
    );
    // Assert {ok, 5}.  If y_stack truncation corrupts the Y-register frame,
    // the result will be wrong or the process will fault before reaching here.
    let value = result.expect_ok();
    match value.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => {
            match elems[0].view() {
                ReprView::Atom(a) => assert_eq!(
                    a.atom().as_str(),
                    "ok",
                    "y_stack truncation: first element must be 'ok'"
                ),
                other => panic!("y_stack truncation: expected 'ok' atom, got {other:?}"),
            }
            assert_eq!(
                elems[1],
                Term::from(5i64),
                "y_stack truncation: 10 div 2 must be 5"
            );
        }
        other => panic!("y_stack truncation: expected {{ok, 5}}, got {other:?}"),
    }
}
