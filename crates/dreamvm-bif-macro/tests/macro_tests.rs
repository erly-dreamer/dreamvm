//! Compile-time contract tests for the `#[bif]` macro.
//!
//! Compile-fail cases pin diagnostics for invalid attributes and signatures.
//! Compile-pass fixtures exercise the generated normal, process-aware, and
//! lexical shims against the public component traits. Runtime behavior lives
//! in the real BIF crates and Rustler scheduler fixture consumers.

#[test]
fn compile_fail_tests() {
    let t = trybuild::TestCases::new();
    // Module resolution, lexical callback shape, and authored metadata errors.
    t.compile_fail("tests/compile_fail/missing_module.rs");
    t.compile_fail("tests/compile_fail/owning_signature.rs");
    t.compile_fail("tests/compile_fail/unknown_key.rs");
    t.compile_fail("tests/compile_fail/wants_env.rs");
    t.compile_fail("tests/compile_fail/duplicate_charge_owner.rs");
    t.compile_fail("tests/compile_fail/invalid_charge_owner.rs");
    t.compile_fail("tests/compile_fail/cost_arg0.rs");
    t.compile_fail("tests/compile_fail/cost_arg_out_of_range.rs");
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

#[test]
fn v2_and_compat_v1_compile_pass() {
    let t = trybuild::TestCases::new();
    t.pass("tests/compile_pass/v2_and_compat_v1.rs");
}
