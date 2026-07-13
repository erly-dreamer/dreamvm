//! Compile-time contracts for Rust-authored supervision trees.

#[test]
fn unsupported_supervision_shapes_are_not_authorable() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/supervisor_spec/*.rs");
}
