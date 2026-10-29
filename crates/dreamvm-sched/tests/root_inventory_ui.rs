#![cfg(feature = "beam")]

//! Compile-time boundary for the scheduler-owned root-category seal.

#[test]
fn root_category_seal_cannot_be_forged_outside_the_scheduler() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/root_inventory/private_category_seal.rs");
}
