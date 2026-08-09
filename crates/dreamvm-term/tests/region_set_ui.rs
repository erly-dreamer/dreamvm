//! Compile-time ownership boundaries for the private RegionSet owner core.

#[cfg(all(feature = "term-heap-kernel-migration", target_pointer_width = "64"))]
#[test]
fn region_set_owner_is_move_only_thread_affine_and_privately_constructed() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/region_set/*.rs");
}
