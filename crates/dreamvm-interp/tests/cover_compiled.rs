//! Coverage-instrumentation opcodes -- load + run differential test.
//!
//! OTP 27+ `cover:compile_beam/1` rewrites a module with the native-coverage
//! `executable_line/2` opcode (one marker per executable source line); the
//! line-level debugger (`+beam_debug_info`) emits `debug_line/4` markers. Both
//! are line-marker no-ops for execution in a non-JIT interpreter -- OTP's
//! `emu/ops.tab` deletes them at load time unless a coverage / line-breakpoint
//! mode is active (which DREAM does not implement; see the module doc for the
//! collection caveat). The bar here is NO SURPRISES: a cover-compiled module
//! must LOAD and RUN with identical results to the un-instrumented module.
//!
//! Fixtures are real `.beam` per ADR 0008. `cover_compiled.beam` (module
//! `cover_target`) is `cover:compile_beam/1` output carrying 11
//! `executable_line` instructions; `debug_line_compiled.beam` (module
//! `debug_line_target`) is `erlc +beam_debug_info` output carrying 17
//! `debug_line` instructions. Both compile from an identical source body
//! (distinct `-module` names so the two coexist in one loader registry)
//! against the mise-pinned OTP 29.0.1; regenerate via
//! `crates/dreamvm-test-fixtures/fixtures/cover_gen/gen_cover_fixtures.escript`.
//!
//! Coverage COLLECTION (the per-line counter bump + `code:get_coverage/2`
//! retrieval) is a separate substrate DREAM does not have; the markers execute
//! as no-ops, so coverage numbers are not gathered. That is invisible to the
//! module's own behaviour -- the instrumented code computes identical results.
//! Every expected value below is what OTP 29.0.1 returns for the same call
//! (captured from `escript`; oracle block at the bottom of this file).

use dreamvm_term::Term;
use dreamvm_test_harness::Harness;

fn cover_harness() -> Harness {
    let mut h = Harness::new();
    h.load_fixture("cover_compiled")
        .expect("cover_compiled.beam (cover:compile_beam output) must load");
    h
}

fn debug_line_harness() -> Harness {
    let mut h = Harness::new();
    h.load_fixture("debug_line_compiled")
        .expect("debug_line_compiled.beam (+beam_debug_info output) must load");
    h
}

fn assert_returns(h: &Harness, module: &str, func: &str, args: &[Term], expected: &str) {
    let result = h.call(module, func, args);
    let got = match result.result {
        Ok(t) => t,
        Err(e) => panic!("{module}:{func}{args:?} errored, expected {expected:?}: {e}"),
    };
    let want = dreamvm_test_harness::parse_term_notation(expected)
        .unwrap_or_else(|e| panic!("expected term {expected:?} failed to parse: {e}"));
    assert_eq!(
        got, want,
        "{module}:{func}{args:?}: DREAM returned {got:?}, OTP 29.0.1 returns {want:?}"
    );
}

// ---------------------------------------------------------------------------
// executable_line (cover:compile_beam)
// ---------------------------------------------------------------------------

#[test]
fn cover_compiled_module_loads_and_runs() {
    let h = cover_harness();
    // OTP: cover_target:run() => {negative,zero,{even,4},{odd,7},15,55}
    assert_returns(
        &h,
        "cover_target",
        "run",
        &[],
        "{negative, zero, {even, 4}, {odd, 7}, 15, 55}",
    );
}

#[test]
fn cover_compiled_guard_clauses_select_correctly() {
    let h = cover_harness();
    // Every classify/1 clause is guarded by an executable_line marker.
    assert_returns(&h, "cover_target", "classify", &[Term::int(-5)], "negative");
    assert_returns(&h, "cover_target", "classify", &[Term::int(0)], "zero");
    assert_returns(&h, "cover_target", "classify", &[Term::int(4)], "{even, 4}");
    assert_returns(&h, "cover_target", "classify", &[Term::int(7)], "{odd, 7}");
}

#[test]
fn cover_compiled_recursion_runs() {
    let h = cover_harness();
    // Tail-recursive accumulator + body-recursive fib both cross line markers.
    assert_returns(
        &h,
        "cover_target",
        "sum_list",
        &[dreamvm_test_harness::parse_term_notation("[1, 2, 3, 4, 5]").unwrap()],
        "15",
    );
    assert_returns(&h, "cover_target", "fib", &[Term::int(10)], "55");
}

// ---------------------------------------------------------------------------
// debug_line (+beam_debug_info)
// ---------------------------------------------------------------------------

#[test]
fn debug_line_compiled_module_loads_and_runs() {
    let h = debug_line_harness();
    assert_returns(
        &h,
        "debug_line_target",
        "run",
        &[],
        "{negative, zero, {even, 4}, {odd, 7}, 15, 55}",
    );
}

#[test]
fn debug_line_compiled_all_paths_run() {
    let h = debug_line_harness();
    let m = "debug_line_target";
    assert_returns(&h, m, "classify", &[Term::int(-5)], "negative");
    assert_returns(&h, m, "classify", &[Term::int(0)], "zero");
    assert_returns(&h, m, "classify", &[Term::int(4)], "{even, 4}");
    assert_returns(&h, m, "classify", &[Term::int(7)], "{odd, 7}");
    assert_returns(&h, m, "fib", &[Term::int(10)], "55");
}

// ---------------------------------------------------------------------------
// OTP 29.0.1 oracle (captured via mise exec -- escript):
//
//   cover_target:run() = {negative,zero,{even,4},{odd,7},15,55}
//   classify(-5)=negative  classify(0)=zero
//   classify(4)={even,4}   classify(7)={odd,7}
//   sum_list([1,2,3,4,5])=15   fib(10)=55
//
// Identical between the un-instrumented, cover-compiled, and +beam_debug_info
// builds -- the coverage/debug markers do not alter observable behaviour.
// ---------------------------------------------------------------------------
