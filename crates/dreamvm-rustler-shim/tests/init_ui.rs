//! Compile-time contracts for the `rustler::init!` compatibility grammar.
//!
//! These fixtures compile as external consumers of the `rustler` facade. The
//! stderr snapshots keep unsupported initialization semantics loud and stable.
//! Regenerate after an intentional diagnostic change with
//! `TRYBUILD=overwrite cargo test -p rustler --test init_ui`.

#[test]
fn init_grammar_matches_the_supported_profile() {
    let tests = trybuild::TestCases::new();
    tests.pass("tests/ui/init/function_list.rs");
    tests.pass("tests/ui/init/load.rs");
    tests.pass("tests/ui/init/load_after_function_list.rs");
    tests.compile_fail("tests/ui/init/invalid_*.rs");
}
