//! The promoted borrow-law tribunal, dreamvm-nif half (v0.8 B3): TermRef's
//! !Send law (F5). See dreamvm-bif-traits/tests/tribunal.rs for the Env half
//! and spikes/type-skeleton for the not-yet-promotable remainder.

#[test]
fn tribunal_compile_fail_cases() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/ui/f5_termref_not_send.rs");
}
