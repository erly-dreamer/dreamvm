//! Compile-time contracts for typed native process homes.

#[test]
fn home_specific_options_do_not_leak_between_specs() {
    let tests = trybuild::TestCases::new();
    tests.compile_fail("tests/ui/process_spec/*.rs");
}
