//! Compile-time contracts for implementation seams hidden by the SDK facade.

#![cfg(feature = "beam")]

mod trybuild_support;

#[test]
fn runtime_assembly_is_not_an_inherent_sdk_surface() {
    let tests = trybuild_support::new_test_cases();
    tests.compile_fail("tests/ui/facade_boundary/*.rs");
}
