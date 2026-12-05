//! Compile-time contracts for typed native process homes.
//!
//! The expected diagnostics name the Fiber home, which owns the only
//! `stack_size` option, so the cases need the `fiber` feature.

#![cfg(feature = "fiber")]

mod trybuild_support;

#[test]
fn home_specific_options_do_not_leak_between_specs() {
    let tests = trybuild_support::new_test_cases();
    tests.compile_fail("tests/ui/process_spec/async_stack_size.rs");
    tests.compile_fail("tests/ui/process_spec/thread_stack_size.rs");
}
