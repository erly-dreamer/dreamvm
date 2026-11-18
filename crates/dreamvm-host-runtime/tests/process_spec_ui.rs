//! Compile-time contracts for typed native process homes.

mod trybuild_support;

#[test]
fn home_specific_options_do_not_leak_between_specs() {
    let tests = trybuild_support::new_test_cases();
    tests.compile_fail("tests/ui/process_spec/*.rs");
}
