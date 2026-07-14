//! Integration tests for the `#[bif]` macro using `trybuild`.
//!
//! ## Test categories
//!
//! **Compile-fail** (all gating at A3):
//! These verify that invalid `#[bif]` invocations produce the correct
//! compile errors. They exercise the macro's parse and validation logic
//! without requiring any runtime types.
//!
//! **Compile-pass** (partial at A3; `wants_process` added at E1):
//! A3's compile-pass tests verify the inner function and metadata constant
//! generation only -- the parts that don't reference `::dreamvm_interp::Process`.
//! The full wrapper tests (exercising `process.set_exception` and
//! `process.charge_reductions`) are deferred to B3 when those methods land
//! on `ProcessImpl`. See the scope doc's Open questions.
//!
//! `wants_process.rs` (added at E1) exercises `#[bif(wants_process = true)]`
//! end-to-end with stub `BifProcess` / `SchedulingPolicy` impls. The generated
//! wrapper is invoked in `main` to confirm the full signature compiles.
//!
//! ## Why not test the normal wrapper at A3
//!
//! The generated wrapper references `::dreamvm_interp::Process<P>` and calls
//! `process.set_exception(exc)` and `process.charge_reductions(cost)`.
//! At A3, `dreamvm-interp`'s `ProcessImpl` does not yet have those methods
//! (they land as part of the B3 process-model integration). The compile-fail
//! tests confirm that the macro's parse/validation logic is correct;
//! the B3 integration tests will confirm the wrapper compiles and behaves
//! correctly with the live runtime types.

#[test]
fn compile_fail_tests() {
    let t = trybuild::TestCases::new();
    t.compile_fail("tests/compile_fail/missing_module.rs");
    t.compile_fail("tests/compile_fail/missing_name.rs");
    t.compile_fail("tests/compile_fail/missing_arity.rs");
    t.compile_fail("tests/compile_fail/missing_cost.rs");
    t.compile_fail("tests/compile_fail/arity_mismatch.rs");
    t.compile_fail("tests/compile_fail/unknown_key.rs");
    t.compile_fail("tests/compile_fail/cost_arg0.rs");
    t.compile_fail("tests/compile_fail/cost_arg_out_of_range.rs");
    // NIF-4 dirty-scheduler type discipline.
    t.compile_fail("tests/compile_fail/dirty_borrowed_param.rs");
    t.compile_fail("tests/compile_fail/dirty_wants_process.rs");
    t.compile_fail("tests/compile_fail/sync_mut_borrow.rs");
    t.compile_fail("tests/compile_fail/sync_borrowed_return.rs");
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
