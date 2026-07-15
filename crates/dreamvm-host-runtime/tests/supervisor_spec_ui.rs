//! Compile-time contracts for Rust-authored supervision trees.

#[test]
fn supervisor_authoring_contracts_are_enforced() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/supervisor_spec/*.rs");
}
