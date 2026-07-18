//! Compile-time contract tests for the `#[bif]` macro.
//!
//! Compile-fail cases pin diagnostics for invalid attributes and signatures.
//! Compile-pass fixtures exercise the generated normal, process-aware, and
//! dirty wrappers against the public component traits. Runtime behavior lives
//! in the adjacent focused integration tests and in the real BIF crates.

#[test]
fn compile_fail_tests() {
    let t = trybuild::TestCases::new();
    // `module` stays required; `name`, `arity`, and `cost` are derived when
    // omitted (see `derived_fields.rs`), so their former missing_* fixtures
    // no longer fail to compile.
    t.compile_fail("tests/compile_fail/missing_module.rs");
    t.compile_fail("tests/compile_fail/arity_mismatch.rs");
    t.compile_fail("tests/compile_fail/unknown_key.rs");
    t.compile_fail("tests/compile_fail/duplicate_charge_owner.rs");
    t.compile_fail("tests/compile_fail/invalid_charge_owner.rs");
    t.compile_fail("tests/compile_fail/cost_arg0.rs");
    t.compile_fail("tests/compile_fail/cost_arg_out_of_range.rs");
    // Dirty-scheduler type discipline.
    t.compile_fail("tests/compile_fail/dirty_borrowed_param.rs");
    t.compile_fail("tests/compile_fail/dirty_term_ref.rs");
    t.compile_fail("tests/compile_fail/dirty_borrowed_view.rs");
    t.compile_fail("tests/compile_fail/dirty_wants_process.rs");
    t.compile_fail("tests/compile_fail/sync_mut_borrow.rs");
    t.compile_fail("tests/compile_fail/sync_borrowed_return.rs");
    t.compile_fail("tests/compile_fail/ambiguous_byte_list_argument.rs");
    t.compile_fail("tests/compile_fail/ambiguous_byte_list_return.rs");
}

#[test]
fn wants_process_compile_pass() {
    let t = trybuild::TestCases::new();
    t.pass("tests/compile_pass/wants_process.rs");
}

#[test]
fn non_process_compile_pass() {
    let t = trybuild::TestCases::new();
    t.pass("tests/compile_pass/non_process.rs");
}

#[test]
fn dirty_compile_pass() {
    let t = trybuild::TestCases::new();
    t.pass("tests/compile_pass/dirty_bif.rs");
}

#[test]
fn derived_fields_compile_pass() {
    let t = trybuild::TestCases::new();
    t.pass("tests/compile_pass/derived_fields.rs");
}

#[test]
fn bif_module_compile_pass() {
    let t = trybuild::TestCases::new();
    t.pass("tests/compile_pass/bif_module.rs");
}

#[test]
fn module_path_compile_pass() {
    let t = trybuild::TestCases::new();
    t.pass("tests/compile_pass/module_path.rs");
}

#[test]
fn bif_module_statement_compile_pass() {
    let t = trybuild::TestCases::new();
    t.pass("tests/compile_pass/bif_module_statement.rs");
}
