//! External-facade compile contracts for `#[rustler::nif]` option handling.
//!
//! Regenerate snapshots after an intentional diagnostic change with
//! `TRYBUILD=overwrite cargo test -p rustler --test nif_ui`.

mod trybuild_support;

#[test]
fn nif_options_match_rustler_precedence_and_scheduling() {
    let tests = trybuild_support::new_test_cases();
    tests.pass("tests/ui/nif/schedule_precedence.rs");
    tests.pass("tests/ui/nif/name_precedence.rs");
    tests.pass("tests/ui/nif/env_first.rs");
    tests.pass("tests/ui/nif/term_normal.rs");
    tests.pass("tests/ui/nif/nested_item_lifetime.rs");
    tests.pass("tests/ui/nif/semantic_returns.rs");
    tests.pass("tests/ui/nif/source_function_scope.rs");
    tests.pass("tests/ui/nif/reserved_names.rs");
    tests.pass("tests/ui/nif/ordinary_helpers.rs");
    tests.pass("tests/ui/nif/dirty_semantic.rs");
    #[cfg(feature = "serde")]
    tests.pass("tests/ui/nif/dirty_serde.rs");
    tests.compile_fail("tests/ui/nif/invalid_control_name.rs");
    tests.compile_fail("tests/ui/nif/invalid_default_name.rs");
    tests.pass("tests/ui/nif/dirty_atom.rs");
    tests.pass("tests/ui/nif/dirty_nested_atom.rs");
    tests.pass("tests/ui/nif/dirty_local_pid_arg.rs");
    tests.pass("tests/ui/nif/dirty_local_pid_result.rs");
    #[cfg(not(feature = "serde"))]
    tests.compile_fail("tests/ui/nif/invalid_feature_absent_serde_term.rs");
    tests.pass("tests/ui/nif/dirty_result_atom.rs");
    tests.pass("tests/ui/nif/dirty_resource_arc.rs");
    tests.pass("tests/ui/nif/dirty_resource_return.rs");
    tests.pass("tests/ui/nif/dirty_qualified_error.rs");
    tests.compile_fail("tests/ui/nif/invalid_env_later.rs");
    tests.compile_fail("tests/ui/nif/invalid_final_name.rs");
    tests.compile_fail("tests/ui/nif/invalid_multiple_env.rs");
    tests.compile_fail("tests/ui/nif/invalid_schedule.rs");
    tests.compile_fail("tests/ui/nif/invalid_unknown_option.rs");
}
