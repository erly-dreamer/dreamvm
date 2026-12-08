//! Compile-time contract tests for the `#[bif]` and `bif_module!` macros.
//!
//! Compile-fail cases pin the diagnostics for invalid attributes and signatures.

#[test]
fn compile_fail_tests() {
    let t = trybuild::TestCases::new();
    // Module resolution, callback shape, and authored metadata errors.
    t.compile_fail("tests/compile_fail/missing_module.rs");
    t.compile_fail("tests/compile_fail/statement_module_names.rs");
    t.compile_fail("tests/compile_fail/owning_signature.rs");
    t.compile_fail("tests/compile_fail/missing_raw.rs");
    t.compile_fail("tests/compile_fail/unknown_key.rs");
    t.compile_fail("tests/compile_fail/wants_env.rs");
    t.compile_fail("tests/compile_fail/duplicate_charge_owner.rs");
    t.compile_fail("tests/compile_fail/invalid_charge_owner.rs");
    t.compile_fail("tests/compile_fail/cost_rejected.rs");
    t.compile_fail("tests/compile_fail/dirty_borrowed_slice.rs");
}

#[test]
fn v2_and_compat_v1_compile_pass() {
    let t = trybuild::TestCases::new();
    t.pass("tests/compile_pass/v2_and_compat_v1.rs");
}
