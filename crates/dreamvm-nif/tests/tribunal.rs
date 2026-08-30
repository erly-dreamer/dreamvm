//! Default-backend legacy conversion coverage.
#![cfg(all(
    feature = "legacy-term-tests",
    not(feature = "term-heap-kernel-migration")
))]

//! Compile-fail coverage for `TermRef`'s thread-bound lifetime.
//!
//! A borrowed VM term cannot be sent to another thread. Context borrowing is
//! covered separately in `dreamvm-bif-traits`.

#[test]
fn tribunal_compile_fail_cases() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/ui/f5_termref_not_send.rs");
}
