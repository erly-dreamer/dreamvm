//! Interpreter-vs-JIT differential for recursion-admission W3: Y-register tuple
//! ops (`get_tuple_element` / `put_tuple2` with a Y operand) and Y-register
//! `swap`.
//!
//! Before W3 a body-recursive function that saved a tuple or a tuple element in a
//! Y slot across the recursive call was rejected whole (the Y operand blocked
//! `get_tuple_element` / `put_tuple2`), forcing the interpreter. W3 admits those
//! via the same shim-spill mechanic `get_list`/`put_list` already ship (a Y src
//! decodes directly; a Y dst is built into a scratch X slot and copied to its Y
//! slot with `shim_move_x_y`). The oracle is JIT-output == interpreter-output.
//!
//! The `jit_ytuple` fixture supplies real OTP-compiled shapes:
//! - `firstsum/1` -- `get_tuple_element` with a Y-register SRC.
//! - `pairbuild/1` -- `put_tuple2` with a Y-register SOURCE.
//! - `nest/1` -- `put_tuple2` with a Y-register DEST (and a Y source).
//! - `keywalk/1` -- `is_tuple {y}` + `test_arity {y}` (W3b): a Y-saved tuple
//!   guard-tested after the recursive call (`case H of {A, _}`), the type-test
//!   analog of the W3a get_tuple_element Y-src admission.
//!
//! Y-register `swap` is a register-allocator artifact not forceable from Erlang
//! source, so it is exercised by constructed IR (X<->Y and Y<->Y).

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    AtomLowerer, DreamModule, FunctionIr, Instruction, Label, Operand, Register, lower,
};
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
/// the results match, and assert the JIT compiled the function (so the
/// differential is JIT-vs-interp and W3 admission actually fired).
fn assert_admits_and_matches(
    module: &DreamModule,
    func: &AtomIndex,
    arity: u32,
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
        arity,
        args,
        bif,
    )
    .expect("run_or_interpret must produce a result");
    assert_eq!(
        jit, interp,
        "{func:?}/{arity}({args:?}): JIT must equal interpreter"
    );
    assert!(
        cache.get_compiled(&module.name, func, arity).is_some()
            && !cache.is_interpreter_only(&module.name, func, arity),
        "{func:?}/{arity} must be JIT-compiled (W3 admission): the differential is \
         only meaningful when the JIT side compiled"
    );
    jit
}

/// Build a `[{K, V}, ...]` proplist term.
fn pairs(kvs: &[(i64, &str)]) -> Term {
    let mut out = Term::nil();
    for (k, v) in kvs.iter().rev() {
        let pair = Term::tuple2(Term::int(*k), Term::atom(v.parse().expect("valid atom")));
        out = Term::cons(pair, out);
    }
    out
}

#[test]
fn w3_ytuple_fixture_shapes_admit_and_match_interpreter() {
    let atoms = AtomTable::default();
    let bif = Arc::new(BifTable::new());
    let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes("jit_ytuple")).expect("parse_beam");
    let module = lower(&repr, &TableLowerer(&atoms), bif.as_ref()).expect("lower");

    let firstsum = atoms.intern("firstsum").expect("firstsum");
    let pairbuild = atoms.intern("pairbuild").expect("pairbuild");
    let nest = atoms.intern("nest").expect("nest");
    let keywalk = atoms.intern("keywalk").expect("keywalk");

    // firstsum: get_tuple_element Y-src. Sum of the first tuple element.
    let list = pairs(&[(3, "a"), (5, "b"), (7, "c")]);
    assert_eq!(
        assert_admits_and_matches(&module, &firstsum, 1, &[list], &bif),
        Term::int(15)
    );
    // Empty list base case (still must admit + return 0).
    assert_eq!(
        assert_admits_and_matches(&module, &firstsum, 1, &[Term::nil()], &bif),
        Term::int(0)
    );

    // pairbuild: put_tuple2 Y-source. Builds a nested {H, {H, ... done}}.
    let heads = Term::cons(Term::int(1), Term::cons(Term::int(2), Term::nil()));
    assert_admits_and_matches(&module, &pairbuild, 1, &[heads], &bif);

    // nest: put_tuple2 Y-dest + Y-source.
    let heads = Term::cons(Term::int(9), Term::cons(Term::int(8), Term::nil()));
    assert_admits_and_matches(&module, &nest, 1, &[heads], &bif);

    // keywalk: is_tuple {y} + test_arity {y} (W3b). A mixed list of 2-tuple
    // heads and a non-tuple head: the tuple heads contribute element(1), the
    // non-tuple head contributes 0. 3 + 5 + 0 + 7 = 15.
    let mixed = Term::cons(
        Term::tuple2(Term::int(3), Term::atom("a".parse().expect("atom"))),
        Term::cons(
            Term::tuple2(Term::int(5), Term::atom("b".parse().expect("atom"))),
            Term::cons(
                Term::atom("foo".parse().expect("atom")),
                Term::cons(
                    Term::tuple2(Term::int(7), Term::atom("c".parse().expect("atom"))),
                    Term::nil(),
                ),
            ),
        ),
    );
    assert_eq!(
        assert_admits_and_matches(&module, &keywalk, 1, &[mixed], &bif),
        Term::int(15)
    );
    // Empty list base case: still admits, returns 0.
    assert_eq!(
        assert_admits_and_matches(&module, &keywalk, 1, &[Term::nil()], &bif),
        Term::int(0)
    );
}

/// Build a single-function module whose body swaps two registers through a Y
/// frame and returns the register named by `ret`. Layout:
///   Allocate N; <moves that seed the Y frame>; Swap a b; Move ret->X0;
///   Deallocate N; Return
fn swap_module(
    atoms: &AtomTable,
    name: &str,
    stack: u16,
    seed: &[(Operand, Register)],
    a: Register,
    b: Register,
    ret: Register,
) -> (DreamModule, AtomIndex) {
    let module_atom = atoms.intern(name).expect("intern module");
    let func_atom = atoms.intern("f").expect("intern f");
    let mut instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom.clone(),
            function: func_atom.clone(),
            arity: 2,
        },
        Instruction::Label { n: 2 },
        Instruction::Allocate {
            stack_need: stack,
            live: 2,
        },
    ];
    for (src, dst) in seed {
        instrs.push(Instruction::Move {
            src: src.clone(),
            dst: *dst,
        });
    }
    instrs.push(Instruction::Swap { a, b });
    instrs.push(Instruction::Move {
        src: Operand::Register(ret),
        dst: Register::X(0),
    });
    instrs.push(Instruction::Deallocate { n: stack });
    instrs.push(Instruction::Return);

    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    let module = DreamModule::with_defaults(
        module_atom,
        vec![FunctionIr {
            name: func_atom.clone(),
            arity: 2,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    (module, func_atom)
}

#[test]
fn w3_swap_with_y_operands_matches_interpreter() {
    let atoms = AtomTable::default();
    let bif = BifTable::new();

    // X<->Y swap: seed Y0 = X0(A), swap Y0 with X1(B) -> Y0=B; return Y0 (=B).
    let (m, f) = swap_module(
        &atoms,
        "swap_xy",
        1,
        &[(Operand::Register(Register::X(0)), Register::Y(0))],
        Register::Y(0),
        Register::X(1),
        Register::Y(0),
    );
    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("compiler");
    let args = [Term::int(11), Term::int(22)];
    let interp = dreamvm_interp::call_function(&m, f.clone(), &args, &bif).expect("interp");
    let jit =
        run_or_interpret(&mut cache, &mut compiler, &m, f.clone(), 2, &args, &bif).expect("jit");
    assert_eq!(interp, Term::int(22), "X<->Y swap returns B");
    assert_eq!(jit, interp, "JIT X<->Y swap must match interpreter");
    assert!(
        cache.get_compiled(&m.name, &f, 2).is_some() && !cache.is_interpreter_only(&m.name, &f, 2),
        "swap with a Y operand must be JIT-compiled (W3)"
    );

    // Y<->Y swap: seed Y0=A, Y1=B, swap Y0<->Y1 -> Y1=A; return Y1 (=A).
    let (m, f) = swap_module(
        &atoms,
        "swap_yy",
        2,
        &[
            (Operand::Register(Register::X(0)), Register::Y(0)),
            (Operand::Register(Register::X(1)), Register::Y(1)),
        ],
        Register::Y(0),
        Register::Y(1),
        Register::Y(1),
    );
    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("compiler");
    let interp = dreamvm_interp::call_function(&m, f.clone(), &args, &bif).expect("interp");
    let jit =
        run_or_interpret(&mut cache, &mut compiler, &m, f.clone(), 2, &args, &bif).expect("jit");
    assert_eq!(interp, Term::int(11), "Y<->Y swap returns A");
    assert_eq!(jit, interp, "JIT Y<->Y swap must match interpreter");
    assert!(
        cache.get_compiled(&m.name, &f, 2).is_some() && !cache.is_interpreter_only(&m.name, &f, 2),
        "Y<->Y swap must be JIT-compiled (W3)"
    );
}
