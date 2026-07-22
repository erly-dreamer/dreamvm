//! Compile-time proofs for the shim's compatibility and implementation boundary.

#[test]
fn declined_and_internal_surfaces_stay_unreachable() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/surface/*.rs");
}
