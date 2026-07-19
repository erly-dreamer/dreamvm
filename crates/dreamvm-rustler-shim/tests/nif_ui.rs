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
    tests.pass("tests/ui/nif/semantic_returns.rs");
    tests.pass("tests/ui/nif/ordinary_helpers.rs");
    tests.compile_fail("tests/ui/nif/invalid_control_name.rs");
    tests.compile_fail("tests/ui/nif/invalid_default_name.rs");
    tests.compile_fail("tests/ui/nif/invalid_dirty_term.rs");
    tests.compile_fail("tests/ui/nif/invalid_dirty_map_iterator.rs");
    tests.compile_fail("tests/ui/nif/invalid_dirty_atom.rs");
    tests.compile_fail("tests/ui/nif/invalid_dirty_nested_atom.rs");
    #[cfg(feature = "serde")]
    tests.compile_fail("tests/ui/nif/invalid_dirty_serde_term.rs");
    #[cfg(feature = "serde")]
    tests.compile_fail("tests/ui/nif/invalid_dirty_serde_term_alias.rs");
    #[cfg(not(feature = "serde"))]
    tests.compile_fail("tests/ui/nif/invalid_feature_absent_serde_term.rs");
    tests.compile_fail("tests/ui/nif/invalid_dirty_fallible.rs");
    tests.compile_fail("tests/ui/nif/invalid_dirty_result_value.rs");
    tests.compile_fail("tests/ui/nif/invalid_dirty_resource_arc.rs");
    tests.compile_fail("tests/ui/nif/invalid_dirty_resource_return.rs");
    tests.compile_fail("tests/ui/nif/invalid_dirty_qualified_error.rs");
    tests.compile_fail("tests/ui/nif/invalid_env_later.rs");
    tests.compile_fail("tests/ui/nif/invalid_final_name.rs");
    tests.compile_fail("tests/ui/nif/invalid_multiple_env.rs");
    tests.compile_fail("tests/ui/nif/invalid_schedule.rs");
    tests.compile_fail("tests/ui/nif/invalid_unknown_option.rs");
}
