//! External-crate coverage for the selected derive boundary.

#![cfg(all(feature = "term-heap-kernel-migration", feature = "derive"))]

#[test]
fn selected_derives_choose_the_dependency_owned_backend() {
    let cases = trybuild::TestCases::new();
    cases.pass("tests/ui-selected/selected_nested.rs");
    cases.compile_fail("tests/ui-selected/unsupported_named_variant.rs");
}
