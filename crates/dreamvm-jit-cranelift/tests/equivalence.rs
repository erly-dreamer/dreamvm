//! Interpreter-vs-JIT differential equivalence tests for
//! `dreamvm-jit-cranelift`.
//!
//! ## Why interpreter-equivalence is the oracle
//!
//! The Tier 1 JIT re-implements interpreter semantics (it emits direct calls
//! to thin shims that perform the same Term operations the interpreter does).
//! The correct oracle for such a JIT is **JIT-output == interpreter-output**:
//! the interpreter already carries the C BEAM differential oracle (ADR 0008),
//! so a JIT that matches the interpreter transitively matches C BEAM. A
//! separate C-BEAM oracle for the JIT would re-prove what the interpreter
//! oracle already covers, and would be circular for the JIT-specific lowering
//! (ADR 0008's "Optional" rationale: an oracle against DREAM's own model is
//! circular). The load-bearing property here is the *delta* between the two
//! execution paths, which is exactly what these tests pin.
//!
//! ## How these tests are structured
//!
//! Each test builds a constructed-IR `DreamModule` that exercises one
//! supported Tier 1 opcode (comparison or type-test) with X-register
//! operands, then:
//!
//! 1. Runs it through the interpreter directly (`call_function`).
//! 2. Runs the SAME module through `run_or_interpret`.
//! 3. Asserts the two results are identical.
//!
//! Under `--features unsafe-jit`, step 2 compiles the function and executes
//! native JIT'd code, so the assertion is a genuine interp-vs-JIT differential
//! check. Without the feature, `run_or_interpret` compiles-then-falls-back to
//! the interpreter, so the assertion degrades to interp-vs-interp (still valid,
//! but the JIT codegen is only *exercised* with the feature enabled -- which is
//! why the meaningful coverage runs under `cargo test --features unsafe-jit`).
//!
//! The comparison family (`IsEqExact`, `IsGe`, `IsLt`, `IsInteger`, `IsAtom`)
//! is wired so that the test's pass-path and fail-path return *different*
//! terms: a mis-lowered branch flips the returned value, so a silent codegen
//! bug surfaces as an inequality between the two paths. `Swap` is exercised by
//! returning the post-swap register so a no-op or wrong-slot lowering shows up.
//!
//! ## Scope
//!
//! These exercise the opcodes that were previously covered only by
//! deopt-rejection tests (Y-register pre-scan), never by execution: a bug in
//! the Cranelift lowering of any of them would have been silent before this
//! suite existed.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, Operand, Register};
use dreamvm_jit_cranelift::{JitCache, JitCompiler, run_or_interpret};
use dreamvm_term::Term;

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// Run a constructed-IR module through both the interpreter and
/// `run_or_interpret`, asserting the results match.
///
/// The entry label is the function body label (the one *after* `FuncInfo`, per
/// BEAM convention). Returns the (identical) result so callers can additionally
/// assert on the concrete value.
fn assert_jit_matches_interp(
    module: &DreamModule,
    func: dreamvm_term::AtomIndex,
    arity: u32,
    args: &[Term],
    bif_table: &BifTable,
) -> Term {
    let interp = dreamvm_interp::call_function(module, func.clone(), args, bif_table)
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
        bif_table,
    )
    .expect("run_or_interpret must produce a result");

    // The equivalence suite only exercises X-register opcodes that are all
    // supported at Tier 1, so the function MUST have compiled. Asserting this
    // keeps the differential check load-bearing: without it, a regression that
    // stops a supposedly-supported opcode from compiling would silently fall
    // back to the interpreter and the test would degrade to interp-vs-interp,
    // passing while the JIT codegen was broken.
    assert!(
        cache.get_compiled(&module.name, &func, arity).is_some(),
        "function must be JIT-compiled (not interpreter-only): the equivalence \
         check is only meaningful when the JIT side actually compiled"
    );
    assert!(
        !cache.is_interpreter_only(&module.name, &func, arity),
        "function must not be marked interpreter-only"
    );

    assert_eq!(
        jit, interp,
        "JIT result must equal interpreter result (differential equivalence)"
    );
    jit
}

/// Build a single-function module whose body is a comparison/type-test that
/// branches: on pass it returns `pass_val`, on fail it returns `fail_val`.
///
/// Layout:
///   L1: FuncInfo
///   L2: <test instr, fail -> L4>
///       Move pass_val -> X0; Return     (test passed -- fell through)
///   L4: Move fail_val -> X0; Return     (test failed -- branched here)
///
/// The `test` closure receives the fail label (L4) and returns the test
/// instruction.
fn branch_module(
    atom_table: &AtomTable,
    module_name: &str,
    func_name: &str,
    arity: u32,
    pass_val: Term,
    fail_val: Term,
    test: impl Fn(Label) -> Instruction,
) -> (DreamModule, dreamvm_term::AtomIndex) {
    let module_atom = atom_table.intern(module_name).expect("intern module");
    let func_atom = atom_table.intern(func_name).expect("intern func");

    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom.clone(),
            function: func_atom.clone(),
            arity,
        },
        Instruction::Label { n: 2 },
        test(Label(4)),
        Instruction::Move {
            src: Operand::Literal(pass_val),
            dst: Register::X(0),
        },
        Instruction::Return,
        Instruction::Label { n: 4 },
        Instruction::Move {
            src: Operand::Literal(fail_val),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];

    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    label_offsets.insert(Label(4), 6);

    let module = DreamModule::with_defaults(
        module_atom,
        vec![FunctionIr {
            name: func_atom.clone(),
            arity,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    (module, func_atom)
}

fn atom_term(table: &AtomTable, name: &str) -> Term {
    Term::atom_indexed(table.intern(name).expect("intern atom term"))
}

// ---------------------------------------------------------------------------
// IsEqExact
// ---------------------------------------------------------------------------

/// `IsEqExact { X0, X1 }`: equal args take the pass path, unequal take fail.
#[test]
fn is_eq_exact_equivalence() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    let (module, func) = branch_module(
        &table,
        "eq_mod",
        "eq_fn",
        2,
        Term::int(1), // pass: equal
        Term::int(0), // fail: not equal
        |fail| Instruction::IsEqExact {
            fail,
            a: Operand::Register(Register::X(0)),
            b: Operand::Register(Register::X(1)),
        },
    );

    // Equal -> pass path -> 1.
    let r = assert_jit_matches_interp(
        &module,
        func.clone(),
        2,
        &[Term::int(7), Term::int(7)],
        &bif,
    );
    assert_eq!(r, Term::int(1), "7 =:= 7 must take pass path");

    // Unequal -> fail path -> 0.
    let r = assert_jit_matches_interp(
        &module,
        func.clone(),
        2,
        &[Term::int(7), Term::int(8)],
        &bif,
    );
    assert_eq!(r, Term::int(0), "7 =:= 8 must take fail path");

    // =:= is type-exact: Int(1) /= Float(1.0) -> fail path.
    let r = assert_jit_matches_interp(&module, func, 2, &[Term::int(1), Term::float(1.0)], &bif);
    assert_eq!(r, Term::int(0), "1 =:= 1.0 must take fail path (=:=)");
}

// ---------------------------------------------------------------------------
// IsGe
// ---------------------------------------------------------------------------

/// `IsGe { X0, X1 }`: X0 >= X1 takes the pass path.
#[test]
fn is_ge_equivalence() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    let (module, func) = branch_module(
        &table,
        "ge_mod",
        "ge_fn",
        2,
        Term::int(1),
        Term::int(0),
        |fail| Instruction::IsGe {
            fail,
            a: Operand::Register(Register::X(0)),
            b: Operand::Register(Register::X(1)),
        },
    );

    for (a, b, expect) in [(5, 3, 1), (3, 3, 1), (3, 5, 0)] {
        let r = assert_jit_matches_interp(
            &module,
            func.clone(),
            2,
            &[Term::int(a), Term::int(b)],
            &bif,
        );
        assert_eq!(r, Term::int(expect), "{a} >= {b}");
    }
}

// ---------------------------------------------------------------------------
// IsLt
// ---------------------------------------------------------------------------

/// `IsLt { X0, X1 }`: X0 < X1 takes the pass path.
#[test]
fn is_lt_equivalence() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    let (module, func) = branch_module(
        &table,
        "lt_mod",
        "lt_fn",
        2,
        Term::int(1),
        Term::int(0),
        |fail| Instruction::IsLt {
            fail,
            a: Operand::Register(Register::X(0)),
            b: Operand::Register(Register::X(1)),
        },
    );

    for (a, b, expect) in [(3, 5, 1), (3, 3, 0), (5, 3, 0)] {
        let r = assert_jit_matches_interp(
            &module,
            func.clone(),
            2,
            &[Term::int(a), Term::int(b)],
            &bif,
        );
        assert_eq!(r, Term::int(expect), "{a} < {b}");
    }
}

// ---------------------------------------------------------------------------
// IsInteger
// ---------------------------------------------------------------------------

/// `IsInteger { X0 }`: integer arg takes the pass path, non-integer the fail.
#[test]
fn is_integer_equivalence() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    let (module, func) = branch_module(
        &table,
        "isint_mod",
        "isint_fn",
        1,
        Term::int(1),
        Term::int(0),
        |fail| Instruction::IsInteger {
            fail,
            src: Operand::Register(Register::X(0)),
        },
    );

    let int_arg = Term::int(42);
    let float_arg = Term::float(4.2);
    let atom_arg = atom_term(&table, "not_an_int");

    let r = assert_jit_matches_interp(&module, func.clone(), 1, &[int_arg], &bif);
    assert_eq!(r, Term::int(1), "integer must take pass path");

    let r = assert_jit_matches_interp(&module, func.clone(), 1, &[float_arg], &bif);
    assert_eq!(r, Term::int(0), "float must take fail path");

    let r = assert_jit_matches_interp(&module, func, 1, &[atom_arg], &bif);
    assert_eq!(r, Term::int(0), "atom must take fail path");
}

// ---------------------------------------------------------------------------
// IsAtom
// ---------------------------------------------------------------------------

/// `IsAtom { X0 }`: atom arg takes the pass path, non-atom the fail.
#[test]
fn is_atom_equivalence() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    let (module, func) = branch_module(
        &table,
        "isatom_mod",
        "isatom_fn",
        1,
        Term::int(1),
        Term::int(0),
        |fail| Instruction::IsAtom {
            fail,
            src: Operand::Register(Register::X(0)),
        },
    );

    let atom_arg = atom_term(&table, "yes_atom");
    let int_arg = Term::int(7);

    let r = assert_jit_matches_interp(&module, func.clone(), 1, &[atom_arg], &bif);
    assert_eq!(r, Term::int(1), "atom must take pass path");

    let r = assert_jit_matches_interp(&module, func, 1, &[int_arg], &bif);
    assert_eq!(r, Term::int(0), "integer must take fail path");
}

// ---------------------------------------------------------------------------
// Swap
// ---------------------------------------------------------------------------

/// `Swap { X0, X1 }` then `Return X0`: the returned value must be the
/// pre-swap X1 (the slots actually exchanged).
///
/// A no-op lowering (the `_ => {}` arm hazard) would return the pre-swap X0,
/// which the interpreter never does -- so the differential catches it.
#[test]
fn swap_equivalence() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    let module_atom = table.intern("swap_mod").expect("intern module");
    let func_atom = table.intern("swap_fn").expect("intern func");

    // L1 FuncInfo L2 Swap{X0,X1} Return  (returns X0, which is the old X1).
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom.clone(),
            function: func_atom.clone(),
            arity: 2,
        },
        Instruction::Label { n: 2 },
        Instruction::Swap {
            a: Register::X(0),
            b: Register::X(1),
        },
        Instruction::Return,
    ];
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

    // X0=11, X1=22 -> after swap X0=22 -> return 22.
    let r = assert_jit_matches_interp(&module, func_atom, 2, &[Term::int(11), Term::int(22)], &bif);
    assert_eq!(
        r,
        Term::int(22),
        "Swap then Return X0 must return the pre-swap X1 (22)"
    );
}

// ---------------------------------------------------------------------------
// Chained type-test + comparison (representative multi-opcode path)
// ---------------------------------------------------------------------------

/// A function that chains `IsInteger` then `IsGe`: only integer args at or
/// above the threshold take the pass path. Exercises two test opcodes feeding
/// the same continuation block, which is the realistic guard-sequence shape.
///
///   L1 FuncInfo
///   L2 IsInteger X0 fail->L4
///      IsGe X0, Lit(10) fail->L4
///      Move Lit(1) -> X0; Return        (both passed)
///   L4 Move Lit(0) -> X0; Return        (either failed)
#[test]
fn chained_is_integer_then_is_ge_equivalence() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    let module_atom = table.intern("chain_mod").expect("intern module");
    let func_atom = table.intern("chain_fn").expect("intern func");

    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom.clone(),
            function: func_atom.clone(),
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::IsInteger {
            fail: Label(4),
            src: Operand::Register(Register::X(0)),
        },
        Instruction::IsGe {
            fail: Label(4),
            a: Operand::Register(Register::X(0)),
            b: Operand::Literal(Term::int(10)),
        },
        Instruction::Move {
            src: Operand::Literal(Term::int(1)),
            dst: Register::X(0),
        },
        Instruction::Return,
        Instruction::Label { n: 4 },
        Instruction::Move {
            src: Operand::Literal(Term::int(0)),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    label_offsets.insert(Label(4), 7);
    let module = DreamModule::with_defaults(
        module_atom,
        vec![FunctionIr {
            name: func_atom.clone(),
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );

    // 15 is an integer >= 10 -> 1.
    let r = assert_jit_matches_interp(&module, func_atom.clone(), 1, &[Term::int(15)], &bif);
    assert_eq!(r, Term::int(1), "15 is int and >= 10");

    // 5 is an integer but < 10 -> 0 (second test fails).
    let r = assert_jit_matches_interp(&module, func_atom.clone(), 1, &[Term::int(5)], &bif);
    assert_eq!(r, Term::int(0), "5 is int but < 10");

    // A float fails the first test -> 0.
    let r = assert_jit_matches_interp(&module, func_atom, 1, &[Term::float(15.0)], &bif);
    assert_eq!(r, Term::int(0), "float fails IsInteger");
}

// ---------------------------------------------------------------------------
// Single-operand type-test cohort
//
// IsPid, IsList, IsNil, IsNonemptyList, IsTuple, IsMap, IsFloat, IsNumber,
// IsBinary. Each was previously a whole-function deopt; the JIT now lowers
// them via a predicate shim that mirrors the interpreter's
// `dispatch::guards::is_*` semantics exactly. The harness asserts the
// function actually JIT-compiled (not interpreter-only), so a regression
// that breaks the lowering surfaces here rather than degrading silently to
// interp-vs-interp.
//
// Each test exercises BOTH a pass-path term and at least one fail-path term,
// plus the cross-shape boundaries that BEAM-compat hinges on (is_number
// accepts floats, is_list accepts nil AND cons, is_binary rejects a sub-byte
// bitstring, is_map accepts a map term, etc.).
// ---------------------------------------------------------------------------

/// Construct a representative non-empty binary term.
fn bin_term() -> Term {
    Term::binary(b"abc".to_vec())
}

/// Construct a small map term `#{1 => 2}`.
fn map_term() -> Term {
    Term::map_from_pairs(vec![(Term::int(1), Term::int(2))])
}

/// Construct a local pid term for the given numeric id.
fn pid_term(table: &AtomTable, id: u32) -> Term {
    let node = table.intern("nonode@nohost").expect("intern node atom");
    let pid = erly_symbols::Pid::new(node.atom().clone(), id, 0, 0);
    Term::pid(dreamvm_term::Pid::new(pid))
}

/// Helper: build a single-arg type-test module and assert JIT == interpreter
/// across a list of `(arg, expected_pass)` cases. `expected_pass == true`
/// means the predicate holds (pass path, returns int 1).
fn assert_type_test(
    table: &AtomTable,
    bif: &BifTable,
    module_name: &str,
    func_name: &str,
    make: impl Fn(Label) -> Instruction,
    cases: &[(Term, bool)],
) {
    let (module, func) = branch_module(
        table,
        module_name,
        func_name,
        1,
        Term::int(1), // pass path
        Term::int(0), // fail path
        make,
    );
    for (arg, expect_pass) in cases {
        let r = assert_jit_matches_interp(&module, func.clone(), 1, std::slice::from_ref(arg), bif);
        let want = if *expect_pass {
            Term::int(1)
        } else {
            Term::int(0)
        };
        assert_eq!(
            r, want,
            "type-test {func_name}: arg {arg:?} expected pass={expect_pass}"
        );
    }
}

#[test]
fn is_pid_equivalence() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    assert_type_test(
        &table,
        &bif,
        "ispid_mod",
        "ispid_fn",
        |fail| Instruction::IsPid {
            fail,
            src: Operand::Register(Register::X(0)),
        },
        &[
            (pid_term(&table, 7), true),
            (Term::int(7), false),
            (atom_term(&table, "not_pid"), false),
            (Term::nil(), false),
        ],
    );
}

#[test]
fn is_nil_equivalence() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    assert_type_test(
        &table,
        &bif,
        "isnil_mod",
        "isnil_fn",
        |fail| Instruction::IsNil {
            fail,
            src: Operand::Register(Register::X(0)),
        },
        &[
            (Term::nil(), true),
            (Term::cons(Term::int(1), Term::nil()), false), // non-empty list is NOT nil
            (Term::int(0), false),
            (atom_term(&table, "nil"), false), // the atom 'nil' is not [] in BEAM
        ],
    );
}

#[test]
fn is_list_equivalence() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    assert_type_test(
        &table,
        &bif,
        "islist_mod",
        "islist_fn",
        |fail| Instruction::IsList {
            fail,
            src: Operand::Register(Register::X(0)),
        },
        &[
            (Term::nil(), true),                            // [] is a list
            (Term::cons(Term::int(1), Term::nil()), true),  // [1] is a list
            (Term::cons(Term::int(1), Term::int(2)), true), // improper list still passes is_list guard (cons)
            (Term::int(0), false),
            (Term::tuple(vec![Term::int(1)]), false),
        ],
    );
}

#[test]
fn is_nonempty_list_equivalence() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    assert_type_test(
        &table,
        &bif,
        "isnel_mod",
        "isnel_fn",
        |fail| Instruction::IsNonemptyList {
            fail,
            src: Operand::Register(Register::X(0)),
        },
        &[
            (Term::cons(Term::int(1), Term::nil()), true),
            (Term::nil(), false), // [] is empty -> fails is_nonempty_list
            (Term::int(0), false),
        ],
    );
}

#[test]
fn is_tuple_equivalence() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    assert_type_test(
        &table,
        &bif,
        "istuple_mod",
        "istuple_fn",
        |fail| Instruction::IsTuple {
            fail,
            src: Operand::Register(Register::X(0)),
        },
        &[
            (Term::tuple(vec![]), true),
            (Term::tuple(vec![Term::int(1), Term::int(2)]), true),
            (Term::nil(), false),
            (Term::cons(Term::int(1), Term::nil()), false),
            (Term::int(0), false),
        ],
    );
}

#[test]
fn is_map_equivalence() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    assert_type_test(
        &table,
        &bif,
        "ismap_mod",
        "ismap_fn",
        |fail| Instruction::IsMap {
            fail,
            src: Operand::Register(Register::X(0)),
        },
        &[
            (map_term(), true),
            (Term::map_from_pairs(vec![]), true), // empty map #{} is still a map
            (Term::tuple(vec![Term::int(1)]), false),
            (Term::nil(), false),
        ],
    );
}

#[test]
fn is_float_equivalence() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    assert_type_test(
        &table,
        &bif,
        "isfloat_mod",
        "isfloat_fn",
        |fail| Instruction::IsFloat {
            fail,
            src: Operand::Register(Register::X(0)),
        },
        &[
            (Term::float(4.2), true),
            (Term::int(4), false), // an integer is NOT a float
            (atom_term(&table, "f"), false),
        ],
    );
}

#[test]
fn is_number_equivalence() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    assert_type_test(
        &table,
        &bif,
        "isnum_mod",
        "isnum_fn",
        |fail| Instruction::IsNumber {
            fail,
            src: Operand::Register(Register::X(0)),
        },
        &[
            (Term::int(7), true),     // integer is a number
            (Term::float(7.5), true), // float is a number
            (atom_term(&table, "n"), false),
            (Term::nil(), false),
        ],
    );
}

#[test]
fn is_binary_equivalence() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    assert_type_test(
        &table,
        &bif,
        "isbin_mod",
        "isbin_fn",
        |fail| Instruction::IsBinary {
            fail,
            src: Operand::Register(Register::X(0)),
        },
        &[
            (bin_term(), true),
            (Term::binary(vec![]), true), // empty binary <<>> is a binary
            (Term::int(0), false),
            (atom_term(&table, "b"), false),
        ],
    );
}

// ---------------------------------------------------------------------------
// IsReference / IsPort / IsFunction / IsBoolean / IsBitstring -- the S0 cohort
// (JIT Tier-2 readiness: widen the leaf type-test set). Each shim mirrors the
// interpreter's `dispatch::guards::is_*` exactly, so JIT == interp is the oracle.
// ---------------------------------------------------------------------------

fn ref_term() -> Term {
    let node = erly_symbols::Atom::known("nonode@nohost");
    Term::reference(dreamvm_term::Ref(
        erly_symbols::Ref::new(node, 0, &[7]).expect("valid ref"),
    ))
}

fn port_term() -> Term {
    let node = erly_symbols::Atom::known("nonode@nohost");
    Term::port(dreamvm_term::Port(erly_symbols::Port::new(node, 99, 5)))
}

fn fun_term(table: &AtomTable, arity: u32) -> Term {
    use dreamvm_term::{FunClosure, FunKind};
    // The fun type-tests only inspect the term's view (`ReprView::Fun`) and its
    // header `arity`; they never resolve the fun, so an unresolvable `fun_label`
    // is fine for the type test.
    Term::fun(FunClosure {
        module: table.intern("m").expect("intern m"),
        function: table.intern("f").expect("intern f"),
        arity,
        fun_label: 0,
        env: vec![],
        index: 0,
        old_uniq: 0,
        new_uniq: None,
        kind: FunKind::Local,
        creator: None,
    })
}

#[test]
fn is_reference_equivalence() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    assert_type_test(
        &table,
        &bif,
        "isref_mod",
        "isref_fn",
        |fail| Instruction::IsReference {
            fail,
            src: Operand::Register(Register::X(0)),
        },
        &[
            (ref_term(), true),
            (Term::int(7), false),
            (atom_term(&table, "r"), false),
            (port_term(), false), // a port is NOT a reference
        ],
    );
}

#[test]
fn is_port_equivalence() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    assert_type_test(
        &table,
        &bif,
        "isport_mod",
        "isport_fn",
        |fail| Instruction::IsPort {
            fail,
            src: Operand::Register(Register::X(0)),
        },
        &[
            (port_term(), true),
            (Term::int(7), false),
            (ref_term(), false), // a reference is NOT a port
        ],
    );
}

#[test]
fn is_function_equivalence() {
    // A real fun takes the pass path; non-funs take fail. JIT == interp on both.
    let table = AtomTable::default();
    let bif = BifTable::new();
    assert_type_test(
        &table,
        &bif,
        "isfun_mod",
        "isfun_fn",
        |fail| Instruction::IsFunction {
            fail,
            src: Operand::Register(Register::X(0)),
        },
        &[
            (fun_term(&table, 1), true),
            (Term::int(7), false),
            (atom_term(&table, "f"), false),
            (Term::nil(), false),
        ],
    );
}

#[test]
fn is_function2_equivalence() {
    // `is_function2 {fail, src, arity}` -- src must be a fun of EXACTLY `arity`
    // args. The required arity is a literal Int operand; the wrong-arity fun and
    // the non-fun both take the fail path. JIT == interp throughout.
    let table = AtomTable::default();
    let bif = BifTable::new();
    assert_type_test(
        &table,
        &bif,
        "isfun2_mod",
        "isfun2_fn",
        |fail| Instruction::IsFunction2 {
            fail,
            src: Operand::Register(Register::X(0)),
            arity: Operand::Literal(Term::int(1)),
        },
        &[
            (fun_term(&table, 1), true),  // arity-1 fun matches required arity 1
            (fun_term(&table, 2), false), // arity-2 fun fails required arity 1
            (Term::int(7), false),        // a non-fun fails
            (atom_term(&table, "f"), false),
        ],
    );
}

#[test]
fn test_arity_equivalence() {
    // `test_arity {fail, src, arity}` -- src is a tuple of EXACTLY `arity`
    // elements (a literal `u32` arity). Right-arity tuple passes; wrong-arity
    // tuple and non-tuples fail. JIT == interp throughout.
    let table = AtomTable::default();
    let bif = BifTable::new();
    assert_type_test(
        &table,
        &bif,
        "testarity_mod",
        "testarity_fn",
        |fail| Instruction::TestArity {
            fail,
            src: Operand::Register(Register::X(0)),
            arity: 2,
        },
        &[
            (Term::tuple(vec![Term::int(1), Term::int(2)]), true), // {1,2} is arity 2
            (Term::tuple(vec![Term::int(1)]), false),              // {1} is arity 1
            (
                Term::tuple(vec![Term::int(1), Term::int(2), Term::int(3)]),
                false,
            ), // arity 3
            (Term::int(7), false),                                 // a non-tuple fails
            (Term::nil(), false), // [] (arity-0 list, not a tuple) fails
        ],
    );
}

#[test]
fn select_tuple_arity_equivalence() {
    // A multi-way branch on a tuple's arity. cases = [(2 -> L4), (3 -> L6)],
    // default L8; each target returns a distinct value so a mis-routed branch
    // surfaces as an inequality. {1,2} -> 2, {1,2,3} -> 3, {1} / non-tuple -> 0.
    let table = AtomTable::default();
    let bif = BifTable::new();
    let module_atom = table.intern("seltup_mod").expect("intern module");
    let func_atom = table.intern("seltup_fn").expect("intern func");
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom.clone(),
            function: func_atom.clone(),
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::SelectTupleArity {
            src: Operand::Register(Register::X(0)),
            fail: Label(8),
            cases: vec![(2, Label(4)), (3, Label(6))],
        },
        Instruction::Label { n: 4 },
        Instruction::Move {
            src: Operand::Literal(Term::int(2)),
            dst: Register::X(0),
        },
        Instruction::Return,
        Instruction::Label { n: 6 },
        Instruction::Move {
            src: Operand::Literal(Term::int(3)),
            dst: Register::X(0),
        },
        Instruction::Return,
        Instruction::Label { n: 8 },
        Instruction::Move {
            src: Operand::Literal(Term::int(0)),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    label_offsets.insert(Label(4), 4);
    label_offsets.insert(Label(6), 7);
    label_offsets.insert(Label(8), 10);
    let module = DreamModule::with_defaults(
        module_atom,
        vec![FunctionIr {
            name: func_atom.clone(),
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );

    for (arg, want) in [
        (Term::tuple(vec![Term::int(1), Term::int(2)]), 2),
        (
            Term::tuple(vec![Term::int(1), Term::int(2), Term::int(3)]),
            3,
        ),
        (Term::tuple(vec![Term::int(1)]), 0), // arity-1 tuple -> default
        (Term::int(99), 0),                   // non-tuple -> default
    ] {
        let r = assert_jit_matches_interp(
            &module,
            func_atom.clone(),
            1,
            std::slice::from_ref(&arg),
            &bif,
        );
        assert_eq!(r, Term::int(want), "select_tuple_arity arg {arg:?}");
    }
}

// ---------------------------------------------------------------------------
// Read-only data access (S1a): GetTupleElement / GetHd / GetTl / GetList.
// Each `op` writes its result into X0; the function then returns X0. On a shape
// mismatch the JIT deopts and the interpreter re-runs + raises -- which the
// harness surfaces as the interpreter side producing an error (so these tests
// pass only well-formed inputs; the mismatch path is the interp's job).
// ---------------------------------------------------------------------------

/// Build a single-data-op module: `L1 FuncInfo L2 <op> Return`. `op` writes X0.
fn data_read_module(
    table: &AtomTable,
    module_name: &str,
    func_name: &str,
    op: Instruction,
) -> (DreamModule, dreamvm_term::AtomIndex) {
    let module_atom = table.intern(module_name).expect("intern module");
    let func_atom = table.intern(func_name).expect("intern func");
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom.clone(),
            function: func_atom.clone(),
            arity: 1,
        },
        Instruction::Label { n: 2 },
        op,
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    let module = DreamModule::with_defaults(
        module_atom,
        vec![FunctionIr {
            name: func_atom.clone(),
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    (module, func_atom)
}

#[test]
fn get_tuple_element_equivalence() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    // X0 = element[1] of the tuple in X0.
    let (module, func) = data_read_module(
        &table,
        "gte_mod",
        "gte_fn",
        Instruction::GetTupleElement {
            src: Operand::Register(Register::X(0)),
            index: 1,
            dst: Register::X(0),
        },
    );
    let arg = Term::tuple(vec![Term::int(10), Term::int(20), Term::int(30)]);
    let r = assert_jit_matches_interp(&module, func, 1, std::slice::from_ref(&arg), &bif);
    assert_eq!(r, Term::int(20), "element[1] of {{10,20,30}}");
}

#[test]
fn get_hd_equivalence() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    let (module, func) = data_read_module(
        &table,
        "ghd_mod",
        "ghd_fn",
        Instruction::GetHd {
            src: Operand::Register(Register::X(0)),
            dst: Register::X(0),
        },
    );
    // X0 = [7 | 8] (an improper cons so head/tail are distinct atoms).
    let arg = Term::cons(Term::int(7), Term::int(8));
    let r = assert_jit_matches_interp(&module, func, 1, std::slice::from_ref(&arg), &bif);
    assert_eq!(r, Term::int(7), "head of [7|8]");
}

#[test]
fn get_tl_equivalence() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    let (module, func) = data_read_module(
        &table,
        "gtl_mod",
        "gtl_fn",
        Instruction::GetTl {
            src: Operand::Register(Register::X(0)),
            dst: Register::X(0),
        },
    );
    let arg = Term::cons(Term::int(7), Term::int(8));
    let r = assert_jit_matches_interp(&module, func, 1, std::slice::from_ref(&arg), &bif);
    assert_eq!(r, Term::int(8), "tail of [7|8]");
}

#[test]
fn get_list_equivalence() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    // hd -> X0, tl -> X1; return X0 (head). A second module returns the tail.
    let (m_hd, f_hd) = data_read_module(
        &table,
        "gl_hd_mod",
        "gl_hd_fn",
        Instruction::GetList {
            src: Operand::Register(Register::X(0)),
            hd: Register::X(0),
            tl: Register::X(1),
        },
    );
    let arg = Term::cons(Term::int(7), Term::int(8));
    let r = assert_jit_matches_interp(&m_hd, f_hd, 1, std::slice::from_ref(&arg), &bif);
    assert_eq!(r, Term::int(7), "get_list head of [7|8]");

    // tl -> X0 to validate the second write lands in the right register.
    let (m_tl, f_tl) = data_read_module(
        &table,
        "gl_tl_mod",
        "gl_tl_fn",
        Instruction::GetList {
            src: Operand::Register(Register::X(0)),
            hd: Register::X(1),
            tl: Register::X(0),
        },
    );
    let r = assert_jit_matches_interp(&m_tl, f_tl, 1, std::slice::from_ref(&arg), &bif);
    assert_eq!(r, Term::int(8), "get_list tail of [7|8]");
}

#[test]
fn put_list_equivalence() {
    // S1b: allocate a cons. X0 = [X0 | X1]. The JIT-allocated cons must equal the
    // interpreter's, proving the allocating shim builds the right cell (DREAM's
    // GC is slot-boundary, so this allocation is identical to the interpreter's).
    let table = AtomTable::default();
    let bif = BifTable::new();
    let module_atom = table.intern("pl_mod").expect("intern module");
    let func_atom = table.intern("pl_fn").expect("intern func");
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom.clone(),
            function: func_atom.clone(),
            arity: 2,
        },
        Instruction::Label { n: 2 },
        Instruction::PutList {
            head: Operand::Register(Register::X(0)),
            tail: Operand::Register(Register::X(1)),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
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
    let args = [Term::int(7), Term::int(8)];
    let r = assert_jit_matches_interp(&module, func_atom, 2, &args, &bif);
    assert_eq!(
        r,
        Term::cons(Term::int(7), Term::int(8)),
        "put_list builds [7 | 8]"
    );
}

#[test]
fn put_tuple_equivalence() {
    // S1b: allocate a tuple {X0, X1, 99}. X0 is BOTH a source element and the
    // dst, so the shim must decode all elements BEFORE overwriting dst (matching
    // the interpreter). The JIT-built tuple must equal the interpreter's.
    let table = AtomTable::default();
    let bif = BifTable::new();
    let module_atom = table.intern("pt_mod").expect("intern module");
    let func_atom = table.intern("pt_fn").expect("intern func");
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom.clone(),
            function: func_atom.clone(),
            arity: 2,
        },
        Instruction::Label { n: 2 },
        Instruction::PutTuple {
            dst: Register::X(0),
            elements: vec![
                Operand::Register(Register::X(0)),
                Operand::Register(Register::X(1)),
                Operand::Literal(Term::int(99)),
            ],
        },
        Instruction::Return,
    ];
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
    let args = [Term::int(7), Term::int(8)];
    let r = assert_jit_matches_interp(&module, func_atom, 2, &args, &bif);
    assert_eq!(
        r,
        Term::tuple(vec![Term::int(7), Term::int(8), Term::int(99)]),
        "put_tuple builds {{7, 8, 99}}"
    );
}

#[test]
fn is_tagged_tuple_equivalence() {
    // A tuple of arity 2 whose element 0 is the atom `rec` passes; a wrong tag,
    // wrong arity, or non-tuple fails. JIT == interp throughout.
    let table = AtomTable::default();
    let bif = BifTable::new();
    let tag = table.intern("rec").expect("intern tag");
    let other = table.intern("other").expect("intern other");
    let rec = |n: i64| Term::tuple(vec![Term::atom_indexed(tag.clone()), Term::int(n)]);
    assert_type_test(
        &table,
        &bif,
        "itt_mod",
        "itt_fn",
        |fail| Instruction::IsTaggedTuple {
            fail,
            src: Operand::Register(Register::X(0)),
            arity: 2,
            tag: tag.clone(),
        },
        &[
            (rec(5), true), // {rec, 5} -- arity 2, tag rec
            (
                Term::tuple(vec![Term::atom_indexed(other.clone()), Term::int(5)]),
                false,
            ), // wrong tag
            (
                Term::tuple(vec![
                    Term::atom_indexed(tag.clone()),
                    Term::int(5),
                    Term::int(6),
                ]),
                false,
            ), // wrong arity
            (Term::int(7), false), // non-tuple
            (atom_term(&table, "rec"), false), // a bare atom, not a tuple
        ],
    );
}

#[test]
fn get_map_elements_equivalence() {
    // ALL-OR-NOTHING multi-key map read. On all keys present -> X1/X2 get the
    // values, then return X1 (key a's value). On any miss / non-map -> branch to
    // fail -> return 0. Covers BOTH map reps: a small `Map` and a large
    // `HamtMap` (>32 entries).
    let table = AtomTable::default();
    let bif = BifTable::new();
    let key_a = Term::atom_indexed(table.intern("a").expect("a"));
    let key_b = Term::atom_indexed(table.intern("b").expect("b"));
    let module_atom = table.intern("gme_mod").expect("intern module");
    let func_atom = table.intern("gme_fn").expect("intern func");
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom.clone(),
            function: func_atom.clone(),
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::GetMapElements {
            fail: Label(4),
            src: Operand::Register(Register::X(0)),
            pairs: vec![
                (Operand::Literal(key_a.clone()), Register::X(1)),
                (Operand::Literal(key_b.clone()), Register::X(2)),
            ],
        },
        Instruction::Move {
            src: Operand::Register(Register::X(1)),
            dst: Register::X(0),
        },
        Instruction::Return,
        Instruction::Label { n: 4 },
        Instruction::Move {
            src: Operand::Literal(Term::int(0)),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    label_offsets.insert(Label(4), 6);
    let module = DreamModule::with_defaults(
        module_atom,
        vec![FunctionIr {
            name: func_atom.clone(),
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );

    // Small map, all keys present -> returns key a's value (10).
    let full = Term::map_from_pairs(vec![
        (key_a.clone(), Term::int(10)),
        (key_b.clone(), Term::int(20)),
    ]);
    let r = assert_jit_matches_interp(
        &module,
        func_atom.clone(),
        1,
        std::slice::from_ref(&full),
        &bif,
    );
    assert_eq!(r, Term::int(10), "small map, all keys present -> a's value");

    // Small map, missing key b -> fail -> 0.
    let partial = Term::map_from_pairs(vec![(key_a.clone(), Term::int(10))]);
    let r = assert_jit_matches_interp(
        &module,
        func_atom.clone(),
        1,
        std::slice::from_ref(&partial),
        &bif,
    );
    assert_eq!(r, Term::int(0), "missing key -> fail");

    // Non-map -> fail -> 0.
    let r = assert_jit_matches_interp(
        &module,
        func_atom.clone(),
        1,
        std::slice::from_ref(&Term::int(7)),
        &bif,
    );
    assert_eq!(r, Term::int(0), "non-map -> fail");

    // LARGE map (>32 entries -> HamtMap rep) that includes a + b: exercises the
    // second lookup arm. All keys present -> a's value (10).
    let mut big_pairs = vec![
        (key_a.clone(), Term::int(10)),
        (key_b.clone(), Term::int(20)),
    ];
    for i in 0..40i64 {
        big_pairs.push((Term::int(i), Term::int(i * 100)));
    }
    let big = Term::map_from_pairs(big_pairs);
    let r = assert_jit_matches_interp(&module, func_atom, 1, std::slice::from_ref(&big), &bif);
    assert_eq!(
        r,
        Term::int(10),
        "large (HamtMap) map, all keys present -> a's value"
    );
}

/// Build a single-`put_map_*` module: `X0 = put_map_*(X0, pairs)`, then return X0.
fn put_map_module(
    table: &AtomTable,
    module_name: &str,
    func_name: &str,
    op: Instruction,
) -> (DreamModule, dreamvm_term::AtomIndex) {
    let module_atom = table.intern(module_name).expect("intern module");
    let func_atom = table.intern(func_name).expect("intern func");
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom.clone(),
            function: func_atom.clone(),
            arity: 1,
        },
        Instruction::Label { n: 2 },
        op,
        Instruction::Return,
        Instruction::Label { n: 4 }, // the fail target (unreached for small maps)
        Instruction::Move {
            src: Operand::Literal(Term::int(0)),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    label_offsets.insert(Label(4), 5);
    let module = DreamModule::with_defaults(
        module_atom,
        vec![FunctionIr {
            name: func_atom.clone(),
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    (module, func_atom)
}

#[test]
fn put_map_assoc_equivalence() {
    // Small-map assoc: {a:1, b:2} #{a => 10, c => 30} -> {a:10, b:2, c:30}. The
    // JIT-built map must equal the interpreter's (the small-Map sorted-Vec merge).
    let table = AtomTable::default();
    let bif = BifTable::new();
    let key_a = Term::atom_indexed(table.intern("a").expect("a"));
    let key_b = Term::atom_indexed(table.intern("b").expect("b"));
    let key_c = Term::atom_indexed(table.intern("c").expect("c"));
    let (module, func) = put_map_module(
        &table,
        "pma_mod",
        "pma_fn",
        Instruction::PutMapAssoc {
            fail: Label(4),
            src: Operand::Register(Register::X(0)),
            dst: Register::X(0),
            pairs: vec![
                (
                    Operand::Literal(key_a.clone()),
                    Operand::Literal(Term::int(10)),
                ),
                (
                    Operand::Literal(key_c.clone()),
                    Operand::Literal(Term::int(30)),
                ),
            ],
        },
    );
    let src = Term::map_from_pairs(vec![
        (key_a.clone(), Term::int(1)),
        (key_b.clone(), Term::int(2)),
    ]);
    let r = assert_jit_matches_interp(&module, func, 1, std::slice::from_ref(&src), &bif);
    let expected = Term::map_from_pairs(vec![
        (key_a.clone(), Term::int(10)),
        (key_b.clone(), Term::int(2)),
        (key_c.clone(), Term::int(30)),
    ]);
    assert_eq!(r, expected, "put_map_assoc updates a + inserts c");
}

#[test]
fn put_map_exact_equivalence() {
    // Small-map exact: {a:1, b:2} #{a := 10, b := 20} (both keys exist) ->
    // {a:10, b:20}. The JIT-built map must equal the interpreter's.
    let table = AtomTable::default();
    let bif = BifTable::new();
    let key_a = Term::atom_indexed(table.intern("a").expect("a"));
    let key_b = Term::atom_indexed(table.intern("b").expect("b"));
    let (module, func) = put_map_module(
        &table,
        "pme_mod",
        "pme_fn",
        Instruction::PutMapExact {
            fail: Label(4),
            src: Operand::Register(Register::X(0)),
            dst: Register::X(0),
            pairs: vec![
                (
                    Operand::Literal(key_a.clone()),
                    Operand::Literal(Term::int(10)),
                ),
                (
                    Operand::Literal(key_b.clone()),
                    Operand::Literal(Term::int(20)),
                ),
            ],
        },
    );
    let src = Term::map_from_pairs(vec![
        (key_a.clone(), Term::int(1)),
        (key_b.clone(), Term::int(2)),
    ]);
    let r = assert_jit_matches_interp(&module, func, 1, std::slice::from_ref(&src), &bif);
    let expected = Term::map_from_pairs(vec![
        (key_a.clone(), Term::int(10)),
        (key_b.clone(), Term::int(20)),
    ]);
    assert_eq!(r, expected, "put_map_exact updates both existing keys");
}

#[test]
fn has_map_fields_equivalence() {
    // A guard: src is a map containing BOTH keys -> pass (1); a missing key or a
    // non-map -> fail (0). JIT == interp.
    let table = AtomTable::default();
    let bif = BifTable::new();
    let key_a = Term::atom_indexed(table.intern("a").expect("a"));
    let key_b = Term::atom_indexed(table.intern("b").expect("b"));
    let (module, func) = branch_module(
        &table,
        "hmf_mod",
        "hmf_fn",
        1,
        Term::int(1),
        Term::int(0),
        |fail| Instruction::HasMapFields {
            fail,
            src: Operand::Register(Register::X(0)),
            keys: vec![
                Operand::Literal(key_a.clone()),
                Operand::Literal(key_b.clone()),
            ],
        },
    );
    let both = Term::map_from_pairs(vec![
        (key_a.clone(), Term::int(1)),
        (key_b.clone(), Term::int(2)),
    ]);
    let r = assert_jit_matches_interp(&module, func.clone(), 1, std::slice::from_ref(&both), &bif);
    assert_eq!(r, Term::int(1), "both keys present -> pass");
    let partial = Term::map_from_pairs(vec![(key_a.clone(), Term::int(1))]);
    let r = assert_jit_matches_interp(
        &module,
        func.clone(),
        1,
        std::slice::from_ref(&partial),
        &bif,
    );
    assert_eq!(r, Term::int(0), "b missing -> fail");
    let r = assert_jit_matches_interp(&module, func, 1, std::slice::from_ref(&Term::int(7)), &bif);
    assert_eq!(r, Term::int(0), "non-map -> fail");
}

#[test]
fn is_boolean_equivalence() {
    // The non-trivial cohort: `is_boolean` is an atom-NAME test (`true`/`false`),
    // not a single repr tag. Both the pass atoms and a non-bool atom are covered.
    let table = AtomTable::default();
    let bif = BifTable::new();
    assert_type_test(
        &table,
        &bif,
        "isbool_mod",
        "isbool_fn",
        |fail| Instruction::IsBoolean {
            fail,
            src: Operand::Register(Register::X(0)),
        },
        &[
            (atom_term(&table, "true"), true),
            (atom_term(&table, "false"), true),
            (atom_term(&table, "maybe"), false), // a non-bool atom fails
            (Term::int(1), false),               // 1 is not the atom true
        ],
    );
}

#[test]
fn is_bitstring_equivalence() {
    // `is_bitstring` is the SUPERSET of `is_binary`: a byte-aligned binary AND a
    // sub-byte bitstring both pass.
    let table = AtomTable::default();
    let bif = BifTable::new();
    let sub_byte = Term::bitstring(std::sync::Arc::from(vec![0b101u8]), 0, 3); // <<5:3>>
    assert_type_test(
        &table,
        &bif,
        "isbitstr_mod",
        "isbitstr_fn",
        |fail| Instruction::IsBitstring {
            fail,
            src: Operand::Register(Register::X(0)),
        },
        &[
            (bin_term(), true),           // byte-aligned binary is a bitstring
            (Term::binary(vec![]), true), // empty binary is a bitstring
            (sub_byte, true),             // sub-byte bitstring <<5:3>> is a bitstring
            (Term::int(0), false),
            (atom_term(&table, "b"), false),
        ],
    );
}

/// A function chaining two NEW cohort opcodes (`IsTuple` then `IsMap` via a
/// nested branch) must JIT-compile end to end and match the interpreter --
/// exercising multiple new fail-label branches in one function, the way real
/// guard sequences appear.
#[test]
fn chained_is_list_then_is_nonempty_list_equivalence() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    let module_atom = table.intern("chain2_mod").expect("intern module");
    let func_atom = table.intern("chain2_fn").expect("intern func");

    // L2: is_list X0 (fail -> L4); is_nonempty_list X0 (fail -> L4);
    //     Move 1 -> X0; Return
    // L4: Move 0 -> X0; Return
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom.clone(),
            function: func_atom.clone(),
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::IsList {
            fail: Label(4),
            src: Operand::Register(Register::X(0)),
        },
        Instruction::IsNonemptyList {
            fail: Label(4),
            src: Operand::Register(Register::X(0)),
        },
        Instruction::Move {
            src: Operand::Literal(Term::int(1)),
            dst: Register::X(0),
        },
        Instruction::Return,
        Instruction::Label { n: 4 },
        Instruction::Move {
            src: Operand::Literal(Term::int(0)),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    label_offsets.insert(Label(4), 7);
    let module = DreamModule::with_defaults(
        module_atom,
        vec![FunctionIr {
            name: func_atom.clone(),
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );

    // Non-empty list passes both -> 1.
    let r = assert_jit_matches_interp(
        &module,
        func_atom.clone(),
        1,
        &[Term::cons(Term::int(1), Term::nil())],
        &bif,
    );
    assert_eq!(r, Term::int(1), "[1] is a list and non-empty");

    // [] passes is_list but fails is_nonempty_list -> 0.
    let r = assert_jit_matches_interp(&module, func_atom.clone(), 1, &[Term::nil()], &bif);
    assert_eq!(r, Term::int(0), "[] is a list but empty");

    // A tuple fails the first test -> 0.
    let r = assert_jit_matches_interp(
        &module,
        func_atom,
        1,
        &[Term::tuple(vec![Term::int(1)])],
        &bif,
    );
    assert_eq!(r, Term::int(0), "tuple is not a list");
}

// ---------------------------------------------------------------------------
// Native-record guards (always branch to fail in DREAM)
// ---------------------------------------------------------------------------

/// `is_any_native_record {fail, src}`: DREAM has no native-record
/// representation, so the guard ALWAYS branches to fail -- no term can satisfy
/// it. The JIT must take the fail path for every input, exactly as the interp
/// does. (The other four record ops -- IsNativeRecord, GetRecordElements,
/// IsRecordAccessible, GetRecordField -- share the identical always-fail
/// codegen arm; IsAnyNativeRecord is the representative with the simplest
/// operand shape.)
#[test]
fn is_any_native_record_deopts_to_interpreter() {
    // Native records (OTP 29 typed records) are now real: `is_any_native_record`
    // succeeds for a record and fails for anything else. The JIT does not lower
    // record opcodes, so a record-bearing function is REJECTED by the pre-scan
    // and runs interpreter-only (the deopt path). This test pins both halves:
    // the function is marked interpreter-only, and the interpreter produces the
    // correct branch for every shape (including an actual native record).
    let table = AtomTable::default();
    let bif = BifTable::new();
    let (module, func) = branch_module(
        &table,
        "rec_mod",
        "rec_fn",
        1,
        Term::int(1), // pass: taken iff the arg IS a native record
        Term::int(0), // fail: taken for every non-record term
        |fail| Instruction::IsAnyNativeRecord {
            fail,
            src: Operand::Register(Register::X(0)),
        },
    );

    // Build an actual native record instance to exercise the pass path.
    let rmod = table.intern("rec_mod").expect("intern rec_mod");
    let rname = table.intern("point").expect("intern point");
    let fx = table.intern("x").expect("intern x");
    let record = Term::native_record(dreamvm_term::NativeRecord {
        module: rmod,
        name: rname,
        is_exported: false,
        fields: vec![(fx, Term::int(42))],
    });

    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("create JitCompiler");
    for (arg, want) in [
        (Term::int(7), Term::int(0)),
        (Term::nil(), Term::int(0)),
        (Term::tuple(vec![Term::int(1), Term::int(2)]), Term::int(0)),
        (record, Term::int(1)),
    ] {
        let got = run_or_interpret(
            &mut cache,
            &mut compiler,
            &module,
            func.clone(),
            1,
            &[arg],
            &bif,
        )
        .expect("run_or_interpret must produce a result");
        assert_eq!(got, want, "is_any_native_record branch mismatch");
    }

    // The record-bearing function must be interpreter-only (JIT deopt), never
    // compiled -- the JIT does not lower native-record opcodes.
    assert!(
        cache.is_interpreter_only(&module.name, &func, 1),
        "a native-record-bearing function must be marked interpreter-only"
    );
    assert!(
        cache.get_compiled(&module.name, &func, 1).is_none(),
        "a native-record-bearing function must not be JIT-compiled"
    );
}

// ---------------------------------------------------------------------------
// S7 step (a): CraneliftLeafJit (the live LeafJitHook)
// ---------------------------------------------------------------------------

/// The Cranelift-backed hook runs a JIT-able leaf natively (returning its
/// result) and DECLINES a non-leaf (returns `None` so the interpreter runs it
/// in-loop with the real process). This is the `try_call` contract the S7 seam
/// in `dreamvm-interp` depends on.
#[cfg(feature = "unsafe-jit")]
#[test]
fn cranelift_leaf_jit_runs_a_leaf_and_declines_a_non_leaf() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    let jit = dreamvm_jit_cranelift::leaf_jit_factory();

    // A JIT-able leaf: `konst/0 -> 42` (Move literal + Return).
    let modname = table.intern("s7_mod").expect("intern module");
    let konst = table.intern("konst").expect("intern konst");
    let konst_instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: modname.clone(),
            function: konst.clone(),
            arity: 0,
        },
        Instruction::Label { n: 2 },
        Instruction::Move {
            src: Operand::Literal(Term::int(42)),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut konst_offsets = dreamvm_ir::LabelOffsets::new();
    konst_offsets.insert(Label(1), 0);
    konst_offsets.insert(Label(2), 2);
    let konst_module = DreamModule::with_defaults(
        modname.clone(),
        vec![FunctionIr {
            name: konst.clone(),
            arity: 0,
            entry: Label(2),
        }],
        konst_instrs,
        konst_offsets,
    );
    // The hook runs over a caller-owned X bank (frame-reuse); supply one.
    let mut x_regs = vec![Term::nil(); 1024];
    // The reduction budget threaded through the hook (a non-looping leaf leaves it
    // unchanged; only a self-tail loop decrements it).
    let mut fcalls = 4000i32;
    // Hotness gate: a leaf is interpreted (None) until it has been called the
    // threshold number of times, THEN compiled + run natively. The first call
    // must be None (the gate delays compilation); within a small bound the hook
    // must start returning the JIT'd result.
    assert!(
        matches!(
            jit.try_call(&konst_module, &konst, 0, &mut x_regs, &bif, &mut fcalls),
            dreamvm_interp::LeafJitOutcome::NotCompiled
        ),
        "the hotness gate must not compile a cold leaf on its first call (NotCompiled)"
    );
    let mut hot_result = None;
    for _ in 0..64 {
        if let dreamvm_interp::LeafJitOutcome::Ran(r) =
            jit.try_call(&konst_module, &konst, 0, &mut x_regs, &bif, &mut fcalls)
        {
            hot_result = Some(r);
            break;
        }
    }
    match hot_result {
        Some(Ok(t)) => assert_eq!(
            t,
            Term::int(42),
            "once hot, the JIT-able leaf must run natively and return its result"
        ),
        other => panic!("expected the leaf to become hot and return Some(Ok(42)), got {other:?}"),
    }

    // A NON-leaf, NON-recursion function the JIT cannot compile: `caller/0`
    // contains a `Send` (an unsupported op) -> the hook must DECLINE
    // (`InterpreterOnly`) so the interpreter runs it. (A self-recursive `Call`
    // now COMPILES in recursion mode -- that path is covered by the dedicated
    // `cranelift_leaf_jit_self_recursion_*` tests below.)
    let caller = table.intern("caller").expect("intern caller");
    let caller_instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: modname.clone(),
            function: caller.clone(),
            arity: 0,
        },
        Instruction::Label { n: 2 },
        Instruction::Send,
        Instruction::Return,
    ];
    let mut caller_offsets = dreamvm_ir::LabelOffsets::new();
    caller_offsets.insert(Label(1), 0);
    caller_offsets.insert(Label(2), 2);
    let caller_module = DreamModule::with_defaults(
        modname,
        vec![FunctionIr {
            name: caller.clone(),
            arity: 0,
            entry: Label(2),
        }],
        caller_instrs,
        caller_offsets,
    );
    // A non-leaf is NotCompiled (cold) until the hotness gate trips, THEN
    // compilation fails and it is declined as InterpreterOnly (permanent) -- the
    // signal the interpreter caches to stop re-asking. It must NEVER run natively.
    let mut became_interp_only = false;
    for _ in 0..64 {
        match jit.try_call(&caller_module, &caller, 0, &mut x_regs, &bif, &mut fcalls) {
            dreamvm_interp::LeafJitOutcome::Ran(_) => {
                panic!("a non-leaf must never run natively")
            }
            dreamvm_interp::LeafJitOutcome::InterpreterOnly => {
                became_interp_only = true;
                break;
            }
            dreamvm_interp::LeafJitOutcome::NotCompiled => {} // cold: past the gate
            dreamvm_interp::LeafJitOutcome::Yielded => {
                panic!("a non-leaf (never compiled) must never yield")
            }
            dreamvm_interp::LeafJitOutcome::Unwound { .. } => {
                panic!("a non-recursive non-leaf must never unwind")
            }
        }
    }
    assert!(
        became_interp_only,
        "a hot non-leaf must be declined as InterpreterOnly so the caller stops re-asking"
    );
}

/// End-to-end S7 composition: with the real Cranelift factory registered (as
/// `Vm::new` does), a LIVE `call_function` run whose `main/0` calls a JIT-able
/// `leaf/0` produces the correct result through the interpreter's `op_call`
/// seam -> per-thread hook -> Cranelift. Proves the whole chain executes (no
/// crash, right answer); the seam-routing and JIT-correctness are pinned
/// separately by the interp mock test and `cranelift_leaf_jit_*`.
#[cfg(feature = "unsafe-jit")]
#[test]
fn s7_live_call_function_runs_a_jitted_leaf() {
    dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);
    let table = AtomTable::default();
    let bif = BifTable::new();
    let modname = table.intern("s7_live").expect("intern module");
    let main = table.intern("s7_live_main").expect("intern main");
    let leaf = table.intern("s7_live_leaf").expect("intern leaf");

    // main/0: call leaf/0; return its result. leaf/0: return 42 (JIT-able).
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: modname.clone(),
            function: main.clone(),
            arity: 0,
        },
        Instruction::Label { n: 2 },
        Instruction::Call {
            arity: 0,
            label: Label(4),
        },
        Instruction::Return,
        Instruction::Label { n: 3 },
        Instruction::FuncInfo {
            module: modname.clone(),
            function: leaf.clone(),
            arity: 0,
        },
        Instruction::Label { n: 4 },
        Instruction::Move {
            src: Operand::Literal(Term::int(42)),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut offsets = dreamvm_ir::LabelOffsets::new();
    offsets.insert(Label(1), 0);
    offsets.insert(Label(2), 2);
    offsets.insert(Label(3), 5);
    offsets.insert(Label(4), 7);
    let module = DreamModule::with_defaults(
        modname,
        vec![
            FunctionIr {
                name: main.clone(),
                arity: 0,
                entry: Label(2),
            },
            FunctionIr {
                name: leaf,
                arity: 0,
                entry: Label(4),
            },
        ],
        instrs,
        offsets,
    );
    let result = dreamvm_interp::call_function(&module, main, &[], &bif)
        .expect("the live JIT-wired run must succeed");
    assert_eq!(
        result,
        Term::int(42),
        "main/0 must return leaf/0's JIT'd result through the live op_call seam"
    );
}

// ---------------------------------------------------------------------------
// S3a: inter-function inlining (a head + its inlined local callees compile into
// ONE native region). See docs/perf/experiments/jit-s3-inter-function-inlining.md.
//
// The oracle is unchanged (JIT == interp). What is new is that the head -- a
// CALL-bearing function that the Tier-1 pre-scan rejected outright -- now
// compiles by splicing its callees. Each test asserts the head actually
// JIT-compiled (region formed) so a regression that stops inlining surfaces
// here rather than degrading silently to interp-only.
// ---------------------------------------------------------------------------

/// Compute a `LabelOffsets` by scanning the instruction stream (mirrors the
/// loader's own label-offset pass), so a multi-function fixture does not need
/// hand-maintained offsets.
fn offsets_by_scan(instrs: &[Instruction]) -> dreamvm_ir::LabelOffsets {
    let mut o = dreamvm_ir::LabelOffsets::new();
    for (i, ins) in instrs.iter().enumerate() {
        if let Instruction::Label { n } = ins {
            o.insert(Label(*n), i);
        }
    }
    o
}

/// `head/2(a, b) = [a | b]` via a single inlined `leaf/2 -> [X0 | X1]`. The head
/// is pure Call+Return; the whole region must compile and match the interpreter.
#[test]
fn s3a_inline_single_leaf() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    let m = table.intern("s3a_single").expect("intern module");
    let head = table.intern("head").expect("intern head");
    let leaf = table.intern("leaf").expect("intern leaf");

    let instrs = vec![
        // head/2: call leaf/2 (args already in X0,X1), return its result.
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: m.clone(),
            function: head.clone(),
            arity: 2,
        },
        Instruction::Label { n: 2 },
        Instruction::Call {
            arity: 2,
            label: Label(4),
        },
        Instruction::Return,
        // leaf/2: X0 = [X0 | X1].
        Instruction::Label { n: 3 },
        Instruction::FuncInfo {
            module: m.clone(),
            function: leaf.clone(),
            arity: 2,
        },
        Instruction::Label { n: 4 },
        Instruction::PutList {
            head: Operand::Register(Register::X(0)),
            tail: Operand::Register(Register::X(1)),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let module = DreamModule::with_defaults(
        m,
        vec![
            FunctionIr {
                name: head.clone(),
                arity: 2,
                entry: Label(2),
            },
            FunctionIr {
                name: leaf,
                arity: 2,
                entry: Label(4),
            },
        ],
        instrs.clone(),
        offsets_by_scan(&instrs),
    );

    let r = assert_jit_matches_interp(&module, head, 2, &[Term::int(7), Term::nil()], &bif);
    assert_eq!(
        r,
        Term::cons(Term::int(7), Term::nil()),
        "head inlines leaf -> [7]"
    );
}

/// The load-bearing Y-frame test: the head holds a live value in its Y-frame
/// ACROSS an inlined call whose callee ALSO allocates and writes its own Y0. Y
/// registers are addressed relative to the top of stack, so the callee's frame
/// nests ABOVE the caller's -- the head's Y0 must survive. An absolute-addressing
/// bug would clobber it and the result would diverge from the interpreter.
#[test]
fn s3a_inline_preserves_caller_y_frame() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    let m = table.intern("s3a_yframe").expect("intern module");
    let head = table.intern("head").expect("intern head");
    let leaf = table.intern("leaf").expect("intern leaf");

    let instrs = vec![
        // head/2(a,b): save a in Y0; call leaf; restore a; return [a | leaf].
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: m.clone(),
            function: head.clone(),
            arity: 2,
        },
        Instruction::Label { n: 2 },
        Instruction::Allocate {
            stack_need: 1,
            live: 2,
        },
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::Y(0),
        },
        Instruction::Call {
            arity: 2,
            label: Label(4),
        },
        Instruction::Move {
            src: Operand::Register(Register::Y(0)),
            dst: Register::X(1),
        },
        Instruction::PutList {
            head: Operand::Register(Register::X(1)),
            tail: Operand::Register(Register::X(0)),
            dst: Register::X(0),
        },
        Instruction::Deallocate { n: 1 },
        Instruction::Return,
        // leaf/2(x,y): allocate its OWN Y0 (above the head's), build [x|y].
        Instruction::Label { n: 3 },
        Instruction::FuncInfo {
            module: m.clone(),
            function: leaf.clone(),
            arity: 2,
        },
        Instruction::Label { n: 4 },
        Instruction::Allocate {
            stack_need: 1,
            live: 2,
        },
        Instruction::Move {
            src: Operand::Register(Register::X(1)),
            dst: Register::Y(0),
        },
        Instruction::PutList {
            head: Operand::Register(Register::X(0)),
            tail: Operand::Register(Register::X(1)),
            dst: Register::X(0),
        },
        Instruction::Move {
            src: Operand::Register(Register::Y(0)),
            dst: Register::X(1),
        },
        Instruction::Deallocate { n: 1 },
        Instruction::Return,
    ];
    let module = DreamModule::with_defaults(
        m,
        vec![
            FunctionIr {
                name: head.clone(),
                arity: 2,
                entry: Label(2),
            },
            FunctionIr {
                name: leaf,
                arity: 2,
                entry: Label(4),
            },
        ],
        instrs.clone(),
        offsets_by_scan(&instrs),
    );

    // a=7, b=nil: leaf(7,nil)=[7]; head restores a=7, builds [7 | [7]] = [7,7].
    let r = assert_jit_matches_interp(&module, head, 2, &[Term::int(7), Term::nil()], &bif);
    assert_eq!(
        r,
        Term::cons(Term::int(7), Term::cons(Term::int(7), Term::nil())),
        "head's Y0 must survive the inlined callee's own Y-frame"
    );
}

/// Nested inlining: `outer -> mid -> inner`, three functions folded into one
/// region (a callee that itself calls a callee). Exercises the recursive
/// `emit_instrs` splice + the per-splice label namespace across two levels.
#[test]
fn s3a_nested_inline_leaf_calls_leaf() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    let m = table.intern("s3a_nested").expect("intern module");
    let outer = table.intern("outer").expect("intern outer");
    let mid = table.intern("mid").expect("intern mid");
    let inner = table.intern("inner").expect("intern inner");

    let instrs = vec![
        // outer/1: call mid/1; return.
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: m.clone(),
            function: outer.clone(),
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::Call {
            arity: 1,
            label: Label(4),
        },
        Instruction::Return,
        // mid/1: X0 = [X0]; call inner/1; return.
        Instruction::Label { n: 3 },
        Instruction::FuncInfo {
            module: m.clone(),
            function: mid.clone(),
            arity: 1,
        },
        Instruction::Label { n: 4 },
        Instruction::PutList {
            head: Operand::Register(Register::X(0)),
            tail: Operand::Literal(Term::nil()),
            dst: Register::X(0),
        },
        Instruction::Call {
            arity: 1,
            label: Label(6),
        },
        Instruction::Return,
        // inner/1: X0 = [X0]; return.
        Instruction::Label { n: 5 },
        Instruction::FuncInfo {
            module: m.clone(),
            function: inner.clone(),
            arity: 1,
        },
        Instruction::Label { n: 6 },
        Instruction::PutList {
            head: Operand::Register(Register::X(0)),
            tail: Operand::Literal(Term::nil()),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let module = DreamModule::with_defaults(
        m,
        vec![
            FunctionIr {
                name: outer.clone(),
                arity: 1,
                entry: Label(2),
            },
            FunctionIr {
                name: mid,
                arity: 1,
                entry: Label(4),
            },
            FunctionIr {
                name: inner,
                arity: 1,
                entry: Label(6),
            },
        ],
        instrs.clone(),
        offsets_by_scan(&instrs),
    );

    // outer(7): mid -> [7]; inner -> [[7]].
    let r = assert_jit_matches_interp(&module, outer, 1, &[Term::int(7)], &bif);
    assert_eq!(
        r,
        Term::cons(Term::cons(Term::int(7), Term::nil()), Term::nil()),
        "outer -> mid -> inner nested inline -> [[7]]"
    );
}

/// A deopt raised INSIDE an inlined callee must re-run the WHOLE region from the
/// head's saved args (S3a whole-region re-run-from-args). `put_map_assoc` on a
/// large (HamtMap) source deopts -- the JIT handles only the small `Map` rep --
/// so the region deopts and the interpreter re-runs the head from its original
/// map, producing the identical result. The small-map case takes the native
/// path (no deopt). Both must equal the interpreter.
#[test]
fn s3a_deopt_reruns_whole_region() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    let m = table.intern("s3a_deopt").expect("intern module");
    let head = table.intern("head").expect("intern head");
    let leaf = table.intern("leaf").expect("intern leaf");
    let key_existing = Term::atom_indexed(table.intern("x1").expect("x1"));
    let key_new = Term::atom_indexed(table.intern("new_key").expect("new_key"));

    let instrs = vec![
        // head/1(m): call leaf/1; return.
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: m.clone(),
            function: head.clone(),
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::Call {
            arity: 1,
            label: Label(4),
        },
        Instruction::Return,
        // leaf/1(m): X0 = m #{new_key => 99}; return.
        Instruction::Label { n: 3 },
        Instruction::FuncInfo {
            module: m.clone(),
            function: leaf.clone(),
            arity: 1,
        },
        Instruction::Label { n: 4 },
        Instruction::PutMapAssoc {
            fail: Label(0),
            src: Operand::Register(Register::X(0)),
            dst: Register::X(0),
            pairs: vec![(
                Operand::Literal(key_new.clone()),
                Operand::Literal(Term::int(99)),
            )],
        },
        Instruction::Return,
    ];
    let module = DreamModule::with_defaults(
        m,
        vec![
            FunctionIr {
                name: head.clone(),
                arity: 1,
                entry: Label(2),
            },
            FunctionIr {
                name: leaf,
                arity: 1,
                entry: Label(4),
            },
        ],
        instrs.clone(),
        offsets_by_scan(&instrs),
    );

    // Small map -> native put_map_assoc (no deopt).
    let small = Term::map_from_pairs(vec![(key_existing.clone(), Term::int(1))]);
    let r = assert_jit_matches_interp(&module, head.clone(), 1, std::slice::from_ref(&small), &bif);
    let want_small = Term::map_from_pairs(vec![
        (key_existing.clone(), Term::int(1)),
        (key_new.clone(), Term::int(99)),
    ]);
    assert_eq!(r, want_small, "small-map assoc through the inlined leaf");

    // Large (HamtMap, >32 entries) source -> the inlined put_map_assoc deopts ->
    // the WHOLE region re-runs from the head's saved map in the interpreter.
    let mut big_pairs = vec![(key_existing.clone(), Term::int(1))];
    for i in 0..40i64 {
        big_pairs.push((Term::int(i), Term::int(i * 10)));
    }
    let big = Term::map_from_pairs(big_pairs.clone());
    let r = assert_jit_matches_interp(&module, head, 1, std::slice::from_ref(&big), &bif);
    let mut want_big_pairs = big_pairs;
    want_big_pairs.push((key_new, Term::int(99)));
    let want_big = Term::map_from_pairs(want_big_pairs);
    assert_eq!(
        r, want_big,
        "HamtMap assoc deopts inside the inlined leaf and re-runs the whole region"
    );
}

/// A self-recursive head is never INLINED (that would splice unboundedly -- the
/// S3a cycle guard). It is instead compiled in RECURSION MODE (Shape-1
/// unwind-to-interpreter): a native self-call that unwinds on budget/burst
/// exhaustion. This handcrafted `rec/1` list-walker (non-tail `Call` + `Return`)
/// walks a short list -- only a couple of frames deep, so `run_or_interpret`
/// completes it natively -- and must match the interpreter's `done` result.
#[test]
fn recursion_mode_list_walker_matches_interpreter() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    let m = table.intern("s3a_rec").expect("intern module");
    let rec = table.intern("rec").expect("intern rec");
    let done = table.intern("done").expect("intern done");

    // rec/1(list): if [] -> return `done`; else tl -> X0, recurse.
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: m.clone(),
            function: rec.clone(),
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::IsNil {
            fail: Label(4),
            src: Operand::Register(Register::X(0)),
        },
        Instruction::Move {
            src: Operand::Literal(Term::atom_indexed(done.clone())),
            dst: Register::X(0),
        },
        Instruction::Return,
        Instruction::Label { n: 4 },
        Instruction::GetTl {
            src: Operand::Register(Register::X(0)),
            dst: Register::X(0),
        },
        Instruction::Call {
            arity: 1,
            label: Label(2),
        },
        Instruction::Return,
    ];
    let module = DreamModule::with_defaults(
        m.clone(),
        vec![FunctionIr {
            name: rec.clone(),
            arity: 1,
            entry: Label(2),
        }],
        instrs.clone(),
        offsets_by_scan(&instrs),
    );

    let list = Term::cons(Term::int(1), Term::cons(Term::int(2), Term::nil()));
    let interp =
        dreamvm_interp::call_function(&module, rec.clone(), std::slice::from_ref(&list), &bif)
            .expect("interp must walk the list");

    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("create JitCompiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        rec.clone(),
        1,
        std::slice::from_ref(&list),
        &bif,
    )
    .expect("run_or_interpret must produce a result");

    assert!(
        !cache.is_interpreter_only(&module.name, &rec, 1),
        "a self-recursive head compiles in recursion mode, not interpreter-only"
    );
    let compiled = cache
        .get_compiled(&module.name, &rec, 1)
        .expect("a self-recursive head must be compiled in recursion mode");
    assert!(
        compiled.recursive,
        "the self-recursive head must be flagged recursion-mode"
    );
    assert_eq!(
        jit, interp,
        "the JIT recursion result must match the interpreter"
    );
    assert_eq!(
        jit,
        Term::atom_indexed(done),
        "rec walks to [] and returns `done`"
    );
}

/// Whole-region rejection: if ANY callee contains a non-inlinable op (here a
/// `Jump`, which the JIT does not support), the entire region is rejected and
/// the head stays interpreter-only -- there are no partial regions in S3a. The
/// interpreter still runs it correctly.
#[test]
fn s3a_non_inlinable_callee_rejects_whole_region() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    let m = table.intern("s3a_reject").expect("intern module");
    let head = table.intern("head").expect("intern head");
    let bad = table.intern("bad").expect("intern bad");

    let instrs = vec![
        // head/1: call bad/1; return.
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: m.clone(),
            function: head.clone(),
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::Call {
            arity: 1,
            label: Label(4),
        },
        Instruction::Return,
        // bad/1: Jump L6 (JIT-unsupported); L6: return X0 unchanged.
        Instruction::Label { n: 3 },
        Instruction::FuncInfo {
            module: m.clone(),
            function: bad.clone(),
            arity: 1,
        },
        Instruction::Label { n: 4 },
        Instruction::Jump { label: Label(6) },
        Instruction::Label { n: 6 },
        Instruction::Return,
    ];
    let module = DreamModule::with_defaults(
        m.clone(),
        vec![
            FunctionIr {
                name: head.clone(),
                arity: 1,
                entry: Label(2),
            },
            FunctionIr {
                name: bad,
                arity: 1,
                entry: Label(4),
            },
        ],
        instrs.clone(),
        offsets_by_scan(&instrs),
    );

    let arg = Term::int(42);
    let interp =
        dreamvm_interp::call_function(&module, head.clone(), std::slice::from_ref(&arg), &bif)
            .expect("interp runs the head");

    let mut cache = JitCache::new();
    let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("create JitCompiler");
    let jit = run_or_interpret(
        &mut cache,
        &mut compiler,
        &module,
        head.clone(),
        1,
        std::slice::from_ref(&arg),
        &bif,
    )
    .expect("run_or_interpret must produce a result");

    assert!(
        cache.is_interpreter_only(&module.name, &head, 1),
        "a region with a non-inlinable callee must be rejected whole (interpreter-only)"
    );
    assert_eq!(jit, interp);
    assert_eq!(
        jit,
        Term::int(42),
        "head returns bad/1's passthrough result"
    );
}

// ---------------------------------------------------------------------------
// S3d: native JIT->JIT calls (a callee reached by a real native call, not
// inlined). The v1 policy native-calls a local callee iff it is called >=2
// times in the head's slice (the caller-fold), so these heads call the callee
// TWICE. The oracle is unchanged (JIT == interp); what is new is that the callee
// runs as a separately-compiled native function entered by a native call over
// the shared JitFrame, and a deopt inside it re-runs the WHOLE outermost region.
// ---------------------------------------------------------------------------

/// `head/1(x)` native-calls `leaf/1` TWICE (>=2 -> native, not inlined), each
/// wrapping its arg in a list: leaf(z) = [z], so head(7) = [[7]]. Exercises the
/// native-call ABI end to end: the callee runs over the caller's frame, writes
/// X0, returns OK, and the caller consumes the result and calls it again.
#[test]
fn s3d_native_call_repeated_callee_matches_interp() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    let m = table.intern("s3d_repeat").expect("intern module");
    let head = table.intern("head").expect("intern head");
    let leaf = table.intern("leaf").expect("intern leaf");

    let instrs = vec![
        // head/1: leaf(x); leaf(result); return. leaf is called twice -> native.
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: m.clone(),
            function: head.clone(),
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::Call {
            arity: 1,
            label: Label(4),
        },
        Instruction::Call {
            arity: 1,
            label: Label(4),
        },
        Instruction::Return,
        // leaf/1: X0 = [X0].
        Instruction::Label { n: 3 },
        Instruction::FuncInfo {
            module: m.clone(),
            function: leaf.clone(),
            arity: 1,
        },
        Instruction::Label { n: 4 },
        Instruction::PutList {
            head: Operand::Register(Register::X(0)),
            tail: Operand::Literal(Term::nil()),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let module = DreamModule::with_defaults(
        m,
        vec![
            FunctionIr {
                name: head.clone(),
                arity: 1,
                entry: Label(2),
            },
            FunctionIr {
                name: leaf,
                arity: 1,
                entry: Label(4),
            },
        ],
        instrs.clone(),
        offsets_by_scan(&instrs),
    );

    let r = assert_jit_matches_interp(&module, head, 1, &[Term::int(7)], &bif);
    assert_eq!(
        r,
        Term::cons(Term::cons(Term::int(7), Term::nil()), Term::nil()),
        "head native-calls leaf twice -> [[7]]"
    );
}

/// A deopt INSIDE a native-called callee must propagate up the native chain to
/// the OUTERMOST execute_jit and re-run the whole region from saved args (S3d
/// re-run-from-outermost). `leaf/1` does `put_map_assoc`, which the JIT handles
/// for a small `Map` but DEOPTS on a large `HamtMap`; `head/1` native-calls it
/// twice. Small map: both native calls succeed. Large map: the first native call
/// deopts -> the head propagates -> the outermost re-runs in the interpreter.
/// Both must equal the interpreter (pure region).
#[test]
fn s3d_deopt_inside_native_callee_reruns_whole_region() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    let m = table.intern("s3d_deopt").expect("intern module");
    let head = table.intern("head").expect("intern head");
    let leaf = table.intern("leaf").expect("intern leaf");
    let key_existing = Term::atom_indexed(table.intern("x1").expect("x1"));
    let key_new = Term::atom_indexed(table.intern("nk").expect("nk"));

    let instrs = vec![
        // head/1(m): leaf(m); leaf(result); return. leaf called twice -> native.
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: m.clone(),
            function: head.clone(),
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::Call {
            arity: 1,
            label: Label(4),
        },
        Instruction::Call {
            arity: 1,
            label: Label(4),
        },
        Instruction::Return,
        // leaf/1(m): X0 = m #{nk => 99}.
        Instruction::Label { n: 3 },
        Instruction::FuncInfo {
            module: m.clone(),
            function: leaf.clone(),
            arity: 1,
        },
        Instruction::Label { n: 4 },
        Instruction::PutMapAssoc {
            fail: Label(0),
            src: Operand::Register(Register::X(0)),
            dst: Register::X(0),
            pairs: vec![(
                Operand::Literal(key_new.clone()),
                Operand::Literal(Term::int(99)),
            )],
        },
        Instruction::Return,
    ];
    let module = DreamModule::with_defaults(
        m,
        vec![
            FunctionIr {
                name: head.clone(),
                arity: 1,
                entry: Label(2),
            },
            FunctionIr {
                name: leaf,
                arity: 1,
                entry: Label(4),
            },
        ],
        instrs.clone(),
        offsets_by_scan(&instrs),
    );

    // Small map: both native calls succeed (add/update nk=99).
    let small = Term::map_from_pairs(vec![(key_existing.clone(), Term::int(1))]);
    let r = assert_jit_matches_interp(&module, head.clone(), 1, std::slice::from_ref(&small), &bif);
    let want_small = Term::map_from_pairs(vec![
        (key_existing.clone(), Term::int(1)),
        (key_new.clone(), Term::int(99)),
    ]);
    assert_eq!(r, want_small, "small map via two native calls");

    // Large (HamtMap) map: the first native call to leaf deopts -> the head
    // propagates the deopt -> the outermost re-runs the whole region in interp.
    let mut big_pairs = vec![(key_existing.clone(), Term::int(1))];
    for i in 0..40i64 {
        big_pairs.push((Term::int(i), Term::int(i * 10)));
    }
    let big = Term::map_from_pairs(big_pairs.clone());
    let r = assert_jit_matches_interp(&module, head, 1, std::slice::from_ref(&big), &bif);
    let mut want_big_pairs = big_pairs;
    want_big_pairs.push((key_new, Term::int(99)));
    let want_big = Term::map_from_pairs(want_big_pairs);
    assert_eq!(
        r, want_big,
        "HamtMap deopt inside a native callee re-runs the whole outermost region"
    );
}

// ---------------------------------------------------------------------------
// Tier-2 Y-register operand inline load
// ---------------------------------------------------------------------------

/// The Tier-2 fixnum fast path loads a Y-REGISTER operand inline
/// (`y_regs[y_len-1-i]`, bounds-checked) instead of falling back to
/// `shim_bif2` -- the hot shape of every body-recursive accumulation (fib's
/// `+` reads one operand from its Y frame). `yadd/1` saves X0 into Y0 and
/// computes `Y0 + 1`:
/// - a fixnum argument takes the inline path (result must match the interp
///   across the i61 promotion edge too);
/// - a FLOAT argument fails the Y-operand fixnum guard -> the region deopts
///   and the interpreter computes the float add (the guard-miss edge of the
///   inline Y load).
#[test]
fn tier2_y_operand_add_matches_interpreter_and_deopts_on_float() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    let plus2 = bif
        .lookup("erlang", "+", 2)
        .expect("erlang:+/2 is a registered BIF");

    let module_atom = table.intern("yop_mod").expect("intern module");
    let func_atom = table.intern("yadd").expect("intern func");
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom.clone(),
            function: func_atom.clone(),
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::Allocate {
            stack_need: 1,
            live: 1,
        },
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::Y(0),
        },
        Instruction::GcBif2 {
            fail: Label(0),
            live: 1,
            bif: plus2,
            a: Operand::Register(Register::Y(0)),
            b: Operand::Literal(Term::int(1)),
            dst: Register::X(0),
        },
        Instruction::Deallocate { n: 1 },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    let module = DreamModule::with_defaults(
        module_atom,
        vec![FunctionIr {
            name: func_atom.clone(),
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );

    // Fixnum: the inline Y load + native iadd.
    let r = assert_jit_matches_interp(&module, func_atom.clone(), 1, &[Term::int(41)], &bif);
    assert_eq!(r, Term::int(42), "41 + 1 via the inline Y-operand load");

    // i61 promotion edge: max fixnum + 1 boxes a bignum, same as the interp.
    let r = assert_jit_matches_interp(
        &module,
        func_atom.clone(),
        1,
        &[Term::int(dreamvm_term::fixnum::FIXNUM_MAX)],
        &bif,
    );
    assert_eq!(r.as_int(), None, "FIXNUM_MAX + 1 must promote to a bignum");

    // Float: the Y-operand fixnum guard MISSES -> deopt -> the interpreter
    // computes the float addition.
    let r = assert_jit_matches_interp(&module, func_atom, 1, &[Term::float(0.5)], &bif);
    assert_eq!(r, Term::float(1.5), "0.5 + 1 deopts and floats correctly");
}
