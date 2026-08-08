//! Coverage-instrumentation opcodes -- load + run differential test.
//!
//! OTP 27+ `cover:compile_beam/1` rewrites a module with the native-coverage
//! `executable_line/2` opcode (one marker per executable source line); the
//! line-level debugger (`+beam_debug_info`) emits `debug_line/4` markers. DREAM
//! lowers both to ordinary `line` markers so their source locations enter the
//! module's line table -- the same table OTP's loader records them in
//! (`jit/asm_load.c` `op_executable_line_II` / `op_i_debug_line_IIt`) -- and
//! records the armable `debug_line` sites in the module's breakpoint-line table.
//! Neither changes what the code computes. The bar here is NO SURPRISES: an
//! instrumented module must LOAD and RUN with identical results to the
//! un-instrumented module, and its retained markers must be exactly the ones OTP
//! keeps.
//!
//! Fixtures are real `.beam` per ADR 0008. `cover_compiled.beam` (module
//! `cover_target`) is `cover:compile_beam/1` output carrying 11
//! `executable_line` instructions; `debug_line_compiled.beam` (module
//! `debug_line_target`) is `erlc +beam_debug_info` output carrying 17
//! `debug_line` instructions. Both compile from an identical source body
//! (distinct `-module` names so the two coexist in one loader registry)
//! against the mise-pinned OTP 29.0.5; regenerate via
//! `crates/dreamvm-test-fixtures/fixtures/cover_gen/gen_cover_fixtures.escript`.
//!
//! Coverage COLLECTION (the per-line counter bump + `code:get_coverage/2`
//! retrieval) is a separate substrate DREAM does not have, so coverage numbers
//! are not gathered. That is invisible to the module's own behaviour -- the
//! instrumented code computes identical results.
//!
//! The line-breakpoint side of `debug_line` retention (`erl_debugger`'s
//! enumeration and verdict taxonomy) is covered by `erl_debugger_breakpoints`.
//! Every expected value below is what OTP 29.0.5 returns for the same call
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
        "{module}:{func}{args:?}: DREAM returned {got:?}, OTP 29.0.5 returns {want:?}"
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
// Marker retention
// ---------------------------------------------------------------------------

/// The retained markers put their source lines in the module's line table, and
/// only `line`-kind `debug_line` markers become breakpoint sites.
///
/// Differential oracle (OTP 29.0.5, `erl +D`):
///
///   erl_debugger:breakpoints(debug_line_target) ->
///     {ok, #{{classify,1} => #{5 => false, 7 => false, 9 => false, 11 => false},
///            {fib,1}      => #{21 => false, 22 => false, 23 => false},
///            {module_info,0} => #{}, {module_info,1} => #{},
///            {run,0}      => #{26 => false, 27 => false},
///            {sum_list,1} => #{14 => false},
///            {sum_list,2} => #{17 => false, 19 => false}}}
///   erl_debugger:breakpoints(cover_target) -> every function, every map empty
///   erl_debugger:breakpoint(cover_target, 5, true) -> {error, {unsupported, 5}}
///
/// The `{unsupported, 5}` verdict is the observable proof that a cover marker
/// still contributes a LOCATION: an uninstrumented build of the same source
/// answers `{error, {badkey, 5}}` for that line.
#[test]
fn instrumentation_markers_are_retained_as_locations_and_sites() {
    let debug = load_module("debug_line_compiled");
    let cover = load_module("cover_compiled");

    let mut armable: Vec<u32> = debug.breakpoint_lines.entries().map(|(_, l)| l).collect();
    armable.sort_unstable();
    armable.dedup();
    assert_eq!(
        armable,
        vec![5, 7, 9, 11, 14, 17, 19, 21, 22, 23, 26, 27],
        "+beam_debug_info `line`-kind markers are the armable set; the \
         function-head `entry` markers (4, 13, 16, 25) are not"
    );

    assert!(
        cover.breakpoint_lines.is_empty(),
        "cover instrumentation arms nothing"
    );
    for line in [5, 7, 9, 11, 14, 17, 19, 22] {
        assert!(
            cover.line_map.contains_line(line),
            "cover_target line {line} must still reach the location table"
        );
    }
}

fn load_module(fixture: &str) -> dreamvm_ir::DreamModule {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture))
        .unwrap_or_else(|e| panic!("{fixture}.beam must parse: {e}"));
    let atoms = dreamvm_atom_table::AtomTable::default();
    struct Lowerer<'a>(&'a dreamvm_atom_table::AtomTable);
    impl dreamvm_ir::AtomLowerer for Lowerer<'_> {
        fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
            self.0.intern(atom.as_str()).expect("atom table cap")
        }
    }
    dreamvm_ir::lower(
        &repr,
        &Lowerer(&atoms),
        &dreamvm_bif_erlang::BifTable::new(),
    )
    .unwrap_or_else(|e| panic!("{fixture}.beam must lower: {e}"))
}

// ---------------------------------------------------------------------------
// OTP 29.0.5 oracle (captured via mise exec -- escript):
//
//   cover_target:run() = {negative,zero,{even,4},{odd,7},15,55}
//   classify(-5)=negative  classify(0)=zero
//   classify(4)={even,4}   classify(7)={odd,7}
//   sum_list([1,2,3,4,5])=15   fib(10)=55
//
// Identical between the un-instrumented, cover-compiled, and +beam_debug_info
// builds -- the coverage/debug markers do not alter observable behaviour.
// ---------------------------------------------------------------------------
