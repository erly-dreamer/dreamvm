//! Compile-time ownership boundaries for the unique Fragment lifecycle.

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[test]
fn fragment_lifecycle_authority_is_consuming() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/fragment_lifecycle/*.rs");
}
