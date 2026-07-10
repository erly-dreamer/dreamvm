//! Interpreter-vs-JIT differential for recursion-admission W3b: the
//! never-returning cross-module call-out to `erlang:error/1` / `erlang:nif_error/1`.
//!
//! Before W3b, a body-recursive function whose only cross-module call was a cold
//! `erlang:error(...)` tail was rejected whole (the `call_ext` blocked native
//! admission), forcing the interpreter. W3b admits the call: it lowers to a jump
//! to the deopt/unwind block, so the interpreter re-runs the faulting op and
//! raises the exact OTP exception, while the function's HOT recursive path runs
//! native. The oracle is JIT-output == interpreter-output on the success path,
//! and both raising on the error path.
//!
//! The `jit_error_tail` fixture supplies real OTP-compiled shapes:
//! - `sum_pos/1` -- body recursion with an `erlang:error(badarg)` tail clause.
//! - `prod/1`    -- body recursion with an `erlang:nif_error(...)` base clause.
//! - `lc_double/1` -- a list comprehension whose generated `-lc$` helper carries
//!   the `erlang:error({bad_generator, _})` tail (the exact corpus-unlock shape).
#![cfg(feature = "unsafe-jit")]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_jit_cranelift::{JitCache, JitCompiler, run_or_interpret};
use dreamvm_loader::parse_beam;
use dreamvm_term::{AtomIndex, Term};

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> AtomIndex {
        self.0.intern(atom.as_str()).expect("intern must succeed")
    }
}

/// Run `func(args)` through both the interpreter and `run_or_interpret`, assert
/// the results match, and assert the JIT compiled the function (so W3b admission
/// actually fired -- the differential is JIT-vs-interp, not interp-vs-interp).
fn assert_admits_and_matches(
    module: &DreamModule,
    func: &AtomIndex,
    args: &[Term],
    bif: &BifTable,
) -> Term {
    let interp = dreamvm_interp::call_function(module, func.clone(), args, bif)
        .expect("interpreter must produce a result");
    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("create JitCompiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        module,
        func.clone(),
        1,
        args,
        bif,
    )
    .expect("run_or_interpret must produce a result");
    assert_eq!(
        jit, interp,
        "{func:?}/1({args:?}): JIT must equal interpreter"
    );
    assert!(
        cache.get_compiled(&module.name, func, 1).is_some()
            && !cache.is_interpreter_only(&module.name, func, 1),
        "{func:?}/1 must be JIT-compiled (W3b admission): the differential is only \
         meaningful when the JIT side compiled"
    );
    jit
}

/// Run `func(args)` on the error path: assert BOTH the interpreter and the JIT
/// (which deopts into the interpreter at the error call) raise, AND that the JIT
/// still compiled the function (so admission fired -- the error tail did not
/// force interpreter-only).
fn assert_admits_and_both_raise(
    module: &DreamModule,
    func: &AtomIndex,
    args: &[Term],
    bif: &BifTable,
) {
    let interp = dreamvm_interp::call_function(module, func.clone(), args, bif);
    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("create JitCompiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        module,
        func.clone(),
        1,
        args,
        bif,
    );
    assert!(
        interp.is_err(),
        "{func:?}/1({args:?}): interpreter must raise, got {interp:?}"
    );
    assert!(
        jit.is_err(),
        "{func:?}/1({args:?}): JIT (deopt-to-interp) must raise, got {jit:?}"
    );
    assert!(
        cache.get_compiled(&module.name, func, 1).is_some()
            && !cache.is_interpreter_only(&module.name, func, 1),
        "{func:?}/1 must be JIT-compiled despite the error tail (W3b admission)"
    );
}

fn int_list(xs: &[i64]) -> Term {
    let mut out = Term::nil();
    for x in xs.iter().rev() {
        out = Term::cons(Term::int(*x), out);
    }
    out
}

#[test]
fn w3b_error_tail_shapes_admit_and_match_interpreter() {
    let atoms = AtomTable::default();
    let bif = Arc::new(BifTable::new());
    let repr =
        parse_beam(dreamvm_test_fixtures::fixture_bytes("jit_error_tail")).expect("parse_beam");
    let module = lower(&repr, &TableLowerer(&atoms), bif.as_ref()).expect("lower");

    let sum_pos = atoms.intern("sum_pos").expect("sum_pos");
    let prod = atoms.intern("prod").expect("prod");
    let lc_double = atoms.intern("lc_double").expect("lc_double");

    // sum_pos: recursive success path admits + matches; the erlang:error tail
    // no longer forces interpreter-only.
    assert_eq!(
        assert_admits_and_matches(&module, &sum_pos, &[int_list(&[1, 2, 3])], &bif),
        Term::int(6)
    );
    assert_eq!(
        assert_admits_and_matches(&module, &sum_pos, &[Term::nil()], &bif),
        Term::int(0)
    );
    // sum_pos error path: a non-positive element takes the erlang:error(badarg)
    // clause; JIT deopts and the interpreter raises, same as the interpreter.
    assert_admits_and_both_raise(&module, &sum_pos, &[int_list(&[1, -2, 3])], &bif);

    // prod: nif_error base clause. Success path admits + matches.
    assert_eq!(
        assert_admits_and_matches(&module, &prod, &[int_list(&[2, 3, 4])], &bif),
        Term::int(24)
    );
    // prod([]) hits the erlang:nif_error base clause -> both raise.
    assert_admits_and_both_raise(&module, &prod, &[Term::nil()], &bif);

    // lc_double: the generated -lc$ helper (with its bad_generator error tail)
    // runs; a plain differential validates the comprehension end-to-end (the
    // helper is anonymous, so we assert the observable result, not its
    // compiled-ness by name).
    let args = [int_list(&[1, 2, 3])];
    let interp = dreamvm_interp::call_function(&module, lc_double.clone(), &args, &bif)
        .expect("interp lc_double");
    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("compiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        lc_double,
        1,
        &args,
        &bif,
    )
    .expect("jit lc_double");
    assert_eq!(jit, interp, "lc_double: JIT must equal interpreter");
    assert_eq!(interp, int_list(&[2, 4, 6]));
}
