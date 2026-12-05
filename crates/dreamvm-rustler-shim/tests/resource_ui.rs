//! Compile-time contracts for Rustler resource declarations and normal values.

#[test]
fn resource_declarations_match_rustler_037_source_shapes() {
    let tests = trybuild::TestCases::new();
    tests.pass("tests/ui/resource/registration.rs");
    tests.pass("tests/ui/resource/value.rs");
    tests.pass("tests/ui/resource/operations.rs");
    tests.compile_fail("tests/ui/resource/make_binary_unrelated.rs");
    tests.compile_fail("tests/ui/resource/cfg_typo_reported.rs");
}
