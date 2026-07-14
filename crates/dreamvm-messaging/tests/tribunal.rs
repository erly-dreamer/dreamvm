//! Compile-pass coverage for borrows from owned deliveries.
//!
//! A `TermRef` borrowed from a `Delivery` remains valid across suspension. The
//! borrow belongs to the delivery rather than the mutable VM context used to
//! suspend the process. Slot-backed terms have a different lifetime and are
//! covered by the compile-fail tests in the context-owning crates.

#[test]
fn tribunal_compile_pass_cases() {
    let t = trybuild::TestCases::new();
    t.pass("tests/ui/f3_delivery_borrow_survives_suspend.rs");
}
