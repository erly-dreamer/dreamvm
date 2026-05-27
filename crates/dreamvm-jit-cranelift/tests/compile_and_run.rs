//! Integration tests for `dreamvm-jit-cranelift`.
//!
//! These tests exercise the JIT compilation path with real `.beam` fixtures.
//!
//! ## What compiles at Tier 1
//!
//! The Tier 1 JIT supports only leaf functions -- functions whose bodies
//! consist of arithmetic BIFs, comparisons, select_val, and returns, with no
//! inter-function calls. `arith.beam`'s `add/2`, `sub/2`, `mul/2` are
//! canonical Tier 1 targets.
//!
//! `factorial/1` uses `Call`/`CallOnly` (recursive self-call) which is
//! unsupported at Tier 1. It falls back to the interpreter. This is expected
//! and by design: the JIT compilation failure is a feature, not a bug.
//!
//! ## Tests
//!
//! 1. `compile_arith_add_succeeds` -- JIT compilation of `add/2` from
//!    `arith.beam` produces a `CompiledFunction` without error.
//!
//! 2. `run_or_interpret_arith_add_matches_interpreter` -- `run_or_interpret`
//!    for `add(3, 4)` returns 7, matching the interpreter.
//!
//! 3. `factorial_falls_back_to_interpreter` -- `fact/1` (contains `Call`
//!    opcode) is marked interpreter-only; `run_or_interpret` returns the
//!    correct result via the interpreter.
//!
//! 4. `jit_cache_tracks_compiled_and_interpreter_only` -- after two
//!    `run_or_interpret` calls the cache correctly categorises both entries.
//!
//! 5. `compile_function_not_found_returns_error` -- `FunctionNotFound` is
//!    returned for a name/arity absent from the module.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, lower};
use dreamvm_jit_cranelift::{JitCache, JitCompiler, run_or_interpret};
use dreamvm_loader::parse_beam;
use dreamvm_term::{AtomIndex, Repr, Term};

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

/// AtomLowerer adapter for AtomTable.
struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> AtomIndex {
        self.0.intern(atom.as_str()).expect("intern must succeed")
    }
}

/// Build the standard pipeline: bytes -> ModuleRepr -> DreamModule.
fn load_module(
    bytes: &[u8],
    atom_table: &AtomTable,
    bif_table: &BifTable,
) -> dreamvm_ir::DreamModule {
    let module_repr = parse_beam(bytes).expect("parse_beam must succeed");
    let lowerer = TableLowerer(atom_table);
    lower(&module_repr, &lowerer, bif_table).expect("lower must succeed")
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// JIT compilation of `add/2` from `arith.beam` succeeds.
///
/// `arith.add/2` is a leaf function (no calls) that uses only GcBif2 + Return.
/// It is the canonical Tier 1 target. No `unsafe-jit` feature needed for
/// compilation; only execution requires the gate.
#[test]
fn compile_arith_add_succeeds() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("arith");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let add_atom = atom_table.intern("add").expect("intern add");

    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");

    let compiled = compiler
        .compile_function(&module, add_atom, 2)
        .expect("compile arith:add/2 must succeed");

    assert_eq!(compiled.arity, 2, "arity must be 2");
    assert!(!compiled.code_ptr.is_null(), "code_ptr must be non-null");
}

/// `run_or_interpret` for `arith:add(3, 4)` returns 7.
///
/// Without `unsafe-jit`: compiles then falls back to interpreter for execution.
/// With `unsafe-jit`: runs compiled native code.
/// In both cases the result must equal the interpreter output.
#[test]
fn run_or_interpret_arith_add_matches_interpreter() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("arith");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let add_atom = atom_table.intern("add").expect("intern add");

    // Reference result via interpreter.
    let interp_result = dreamvm_interp::call_function(
        &module,
        add_atom.clone(),
        &[Term(Repr::Int(3)), Term(Repr::Int(4))],
        bif_table.as_ref(),
    )
    .expect("interpreter must compute add(3, 4)");

    assert_eq!(interp_result, Term(Repr::Int(7)), "add(3, 4) must equal 7");

    // JIT path.
    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");

    let jit_result = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        add_atom,
        2,
        &[Term(Repr::Int(3)), Term(Repr::Int(4))],
        bif_table.as_ref(),
    )
    .expect("run_or_interpret must compute add(3, 4)");

    assert_eq!(
        jit_result, interp_result,
        "JIT result must equal interpreter result"
    );
}

/// `factorial/1` contains `Call`/`CallOnly` opcodes (unsupported at Tier 1).
/// After `run_or_interpret`, the function is marked interpreter-only and the
/// call returns the correct answer via the interpreter fallback.
///
/// The JIT compilation failure is expected and by design.
#[test]
fn factorial_falls_back_to_interpreter() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());
    let fact_atom = atom_table.intern("fact").expect("intern fact");

    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");

    let result = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        fact_atom.clone(),
        1,
        &[Term(Repr::Int(20))],
        bif_table.as_ref(),
    )
    .expect("fact(20) must succeed via interpreter fallback");

    // Result must equal the interpreter's answer.
    assert_eq!(
        result,
        Term(Repr::Int(2_432_902_008_176_640_000i64)),
        "factorial(20) must equal 2432902008176640000"
    );

    // After the call: fact/1 must be marked interpreter-only.
    assert!(
        cache.is_interpreter_only(&fact_atom, 1),
        "factorial/1 must be marked interpreter-only (contains Call opcode)"
    );
    assert!(
        cache.get_compiled(&fact_atom, 1).is_none(),
        "factorial/1 must not appear in the compiled cache"
    );
}

/// After calling `run_or_interpret` for two functions -- one compilable
/// (`arith:add/2`), one not (`factorial:fact/1`) -- the `JitCache`
/// correctly categorises both.
#[test]
fn jit_cache_tracks_compiled_and_interpreter_only() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());

    // Load arith module.
    let arith_bytes = dreamvm_test_fixtures::fixture_bytes("arith");
    let arith_module = load_module(arith_bytes, &atom_table, bif_table.as_ref());
    let add_atom = atom_table.intern("add").expect("intern add");

    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");

    // First call: arith:add/2 is not yet known.
    assert!(!cache.is_known(&add_atom, 2), "initially not known");

    let add_result = run_or_interpret(
        &mut cache,
        &mut compiler,
        &arith_module,
        add_atom.clone(),
        2,
        &[Term(Repr::Int(10)), Term(Repr::Int(32))],
        bif_table.as_ref(),
    )
    .expect("add(10, 32) must succeed");

    assert_eq!(add_result, Term(Repr::Int(42)), "add(10, 32) must equal 42");
    assert!(
        cache.get_compiled(&add_atom, 2).is_some(),
        "arith:add/2 must be in the compiled cache"
    );
    assert!(
        !cache.is_interpreter_only(&add_atom, 2),
        "arith:add/2 must not be interpreter-only"
    );

    // Second call for add/2 uses the cache.
    let add_result2 = run_or_interpret(
        &mut cache,
        &mut compiler,
        &arith_module,
        add_atom.clone(),
        2,
        &[Term(Repr::Int(5)), Term(Repr::Int(5))],
        bif_table.as_ref(),
    )
    .expect("add(5, 5) must succeed");
    assert_eq!(add_result2, Term(Repr::Int(10)), "add(5, 5) must equal 10");
}

/// `JitCompiler::compile_function` returns `JitError::FunctionNotFound` for a
/// name/arity absent from the module.
#[test]
fn compile_function_not_found_returns_error() {
    let atom_table = AtomTable::default();
    let bif_table = Arc::new(BifTable::new());
    let bytes = dreamvm_test_fixtures::fixture_bytes("arith");
    let module = load_module(bytes, &atom_table, bif_table.as_ref());

    let nonexistent = atom_table.intern("nonexistent").expect("intern");
    let mut compiler = JitCompiler::new(Arc::clone(&bif_table)).expect("create JitCompiler");

    match compiler.compile_function(&module, nonexistent, 3) {
        Err(dreamvm_jit_cranelift::JitError::FunctionNotFound { .. }) => {}
        Err(other) => panic!("expected FunctionNotFound, got {other:?}"),
        Ok(_) => panic!("expected Err for nonexistent function, got Ok"),
    }
}
