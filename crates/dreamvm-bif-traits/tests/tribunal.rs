//! The promoted borrow-law tribunal (v0.8 B3): the compile-FAIL cases whose
//! types exist at B3, pinned with trybuild so the load-bearing typestate
//! encoding (method-level `where S: IsSuspendable` -> E0277 with the
//! rendered diagnostic) can never silently regress to a hintless E0599.
//! The full tribunal (slot-borrow-across-suspend F2/F3, the C2 Delivery
//! cases) promotes as its types land; the remainder lives in
//! `spikes/type-skeleton`.

#[test]
fn tribunal_compile_fail_cases() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/ui/f1_bif_cannot_suspend.rs");
}
