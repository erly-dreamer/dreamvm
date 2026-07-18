//! External-facade compile contracts for `#[rustler::nif]` option handling.
//!
//! Regenerate snapshots after an intentional diagnostic change with
//! `TRYBUILD=overwrite cargo test -p rustler --test nif_ui`.

#[test]
fn nif_options_match_rustler_precedence_and_scheduling() {
    let tests = trybuild::TestCases::new();
    tests.pass("tests/ui/nif/schedule_precedence.rs");
    tests.pass("tests/ui/nif/name_precedence.rs");
    tests.pass("tests/ui/nif/env_first.rs");
    tests.pass("tests/ui/nif/term_normal.rs");
    tests.compile_fail("tests/ui/nif/invalid_*.rs");
}
