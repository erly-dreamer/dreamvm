//! Compile-time contracts of the async callback contexts.
#![forbid(unsafe_code)]

#[test]
fn surface_ui() {
    let cases = trybuild::TestCases::new();
    cases.pass("tests/ui/pass_*.rs");
    cases.compile_fail("tests/ui/fail_*.rs");
}
