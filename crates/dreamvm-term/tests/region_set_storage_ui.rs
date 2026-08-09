//! Compile-time boundary for ADR 0046's nonescaping B4 evidence scope.

#[cfg(all(
    feature = "unsafe-region-set-storage-tournament",
    target_pointer_width = "64"
))]
#[test]
fn b4_scope_cannot_escape_or_cross_threads() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/region_set_storage/*.rs");
}
