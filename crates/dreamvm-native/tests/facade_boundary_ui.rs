//! Compile-time contracts for implementation seams hidden by the SDK facade.

#[test]
fn runtime_assembly_is_not_an_inherent_sdk_surface() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/facade_boundary/*.rs");
}
