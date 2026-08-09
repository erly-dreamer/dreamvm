//! Compile-time non-escape boundary for the proof-only RegionSet scan owner.

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[test]
fn region_set_scan_owner_cannot_escape_its_higher_ranked_callback() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/root_scan_identity/empty_owner_cannot_escape.rs");
}
