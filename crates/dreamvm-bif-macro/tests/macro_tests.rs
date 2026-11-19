//! Compile-time contract tests for the `#[bif]` and `bif_module!` macros.

#[test]
fn v2_and_compat_v1_compile_pass() {
    let t = trybuild::TestCases::new();
    t.pass("tests/compile_pass/v2_and_compat_v1.rs");
}
