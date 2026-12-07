//! Compile-time UI contracts for same-pid reentrant `#[bif(typed)]` callbacks.

#![cfg(all(feature = "beam-core", feature = "fiber"))]

mod trybuild_support;

#[test]
fn reentrant_bif_ui() {
    let t = trybuild_support::new_test_cases();
    t.pass("tests/ui/reentrant_bif/pass_*.rs");
    t.compile_fail("tests/ui/reentrant_bif/fail_*.rs");
}
