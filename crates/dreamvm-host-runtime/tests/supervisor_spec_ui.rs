//! Compile-time contracts for Rust-authored supervision trees.

mod trybuild_support;

#[test]
fn supervisor_authoring_contracts_are_enforced() {
    let tests = trybuild_support::new_test_cases();
    tests.compile_fail("tests/ui/supervisor_spec/*.rs");
}
