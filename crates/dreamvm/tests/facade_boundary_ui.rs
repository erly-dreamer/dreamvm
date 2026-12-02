//! Compile-time contracts for implementation seams hidden by the SDK facade.

#![cfg(feature = "beam-std")]

mod trybuild_support;

#[test]
fn runtime_assembly_is_not_an_inherent_sdk_surface() {
    let tests = trybuild_support::new_test_cases();
    tests.compile_fail("tests/ui/facade_boundary/*.rs");
}

#[test]
fn mutually_exclusive_cfg_imports_compile() {
    let tests = trybuild_support::new_test_cases();
    tests.pass("tests/ui/import_cfg/*.rs");
}

#[test]
fn active_cfg_import_collisions_fail() {
    let tests = trybuild_support::new_test_cases();
    tests.compile_fail("tests/ui/import_cfg_fail/*.rs");
}
