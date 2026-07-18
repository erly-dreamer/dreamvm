//! Compile-fail proofs for the private call-arena lifetime boundary.

#[test]
fn call_arena_brands_do_not_escape_or_cross_threads() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/call_arena/*.rs");
}
