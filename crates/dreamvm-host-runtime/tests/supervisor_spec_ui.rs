//! Compile-time contracts for Rust-authored supervision trees.

#[test]
fn unsupported_shapes_and_runtime_plumbing_are_not_authorable() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/supervisor_spec/*.rs");
}
