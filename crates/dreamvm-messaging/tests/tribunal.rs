//! The borrow-law tribunal, C2 slice (v0.8): the compile-PASS case whose types
//! land at C2. F3-positive pins the owned-delivery invariant
//! (`03-env-and-suspend.md`): a `TermRef` borrowed from an OWNED `Delivery`
//! survives a suspend, because the borrow ties to the `Delivery`, disjoint from
//! the `&mut Env` the suspend needs. The F2 / F3-NEGATIVE cases (a slot-backed
//! borrow blocking a suspend) ride D3's `arg_ref` surface, per the C2 signature
//! sheet.

#[test]
fn tribunal_compile_pass_cases() {
    let t = trybuild::TestCases::new();
    t.pass("tests/ui/f3_delivery_borrow_survives_suspend.rs");
}
