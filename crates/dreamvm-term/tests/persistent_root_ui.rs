//! Compile-time boundaries for persistent Fragment retirement cohorts.

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[test]
fn persistent_roots_require_complete_closed_cohorts() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/persistent_root/*.rs");
}
