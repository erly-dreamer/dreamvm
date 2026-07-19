//! Compile-time contracts for registration-only Rustler resources.

#[test]
fn resource_declarations_match_rustler_037_source_shapes() {
    let tests = trybuild::TestCases::new();
    tests.pass("tests/ui/resource/registration.rs");
}
