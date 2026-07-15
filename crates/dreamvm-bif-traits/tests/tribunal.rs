//! Compile-fail coverage for the BIF suspension boundary.
//!
//! The method-level `S: IsSuspendable` bound keeps the compiler diagnostic on
//! the missing capability instead of hiding the operation behind method lookup.

#[test]
fn tribunal_compile_fail_cases() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/ui/f1_bif_cannot_suspend.rs");
}
