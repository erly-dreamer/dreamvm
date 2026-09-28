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

#![cfg(not(feature = "term-heap-kernel-migration"))]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
#[cfg(feature = "test-observability")]
use dreamvm_interp::map_update_observation::{
    MapUpdateBackend, MapUpdateOperation, MapUpdateSource, reset_map_update_observation,
    take_map_update_observation,
};
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, ModuleValue, Operand, Register};
#[cfg(feature = "unsafe-jit")]
use dreamvm_jit_cranelift::lattice_activations;
use dreamvm_jit_cranelift::{JitCache, JitCompiler, run_or_interpret};
use dreamvm_term::Term;

mod support;
use support::{
    activate, activated_atom, activated_named_atom, portable_atom_image,
    portable_atom_image_from_indices,
};

macro_rules! lit {
    ($term:expr) => {
        Operand::Literal(Box::new(crate::inline_module_value(&$term)))
    };
}

macro_rules! portable_atoms {
    ($image:ident; $($atom:ident),+ $(,)?) => {
        let ($image, [$($atom),+]) = portable_atom_image_from_indices([$(&$atom),+]);
    };
}

/// Convert the scalar values used by hand-built modules into portable IR.
fn inline_module_value(term: &Term) -> dreamvm_ir::ModuleValue {
    match term.view() {
        dreamvm_term::ReprView::Int(value) => dreamvm_ir::ModuleValue::Small(value),
        dreamvm_term::ReprView::Nil => dreamvm_ir::ModuleValue::Nil,
        _ => panic!("a scalar constructed IR literal must be a fixnum or nil"),
    }
}

fn inline_module_value_with_image(
    image: &dreamvm_ir::PortableModuleAtomImage,
    term: &Term,
) -> dreamvm_ir::ModuleValue {
    match term.view() {
        dreamvm_term::ReprView::Atom(index) => dreamvm_ir::ModuleValue::Atom(
            image
                .locus_of(index.atom())
                .expect("literal atom belongs to the constructed module image"),
        ),
        _ => inline_module_value(term),
    }
}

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
    module: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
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
        cache.get_compiled(module.module(), &func, arity).is_some(),
        "function must be JIT-compiled (not interpreter-only): the equivalence \
         check is only meaningful when the JIT side actually compiled"
    );
    assert!(
        !cache.is_interpreter_only(module.module(), &func, arity),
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
    _atom_table: &AtomTable,
    module_name: &str,
    func_name: &str,
    arity: u32,
    pass_val: Term,
    fail_val: Term,
    test: impl Fn(&dreamvm_ir::PortableModuleAtomImage, Label) -> Instruction,
) -> (
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
    dreamvm_term::AtomIndex,
) {
    let (module, func_atom) =
        branch_module_raw(module_name, func_name, arity, pass_val, fail_val, &[], test);
    let module = activate(module);
    let function = activated_atom(&module, func_atom);
    (module, function)
}

fn branch_module_raw(
    module_name: &str,
    func_name: &str,
    arity: u32,
    pass_val: Term,
    fail_val: Term,
    test_atoms: &[dreamvm_term::AtomIndex],
    test: impl Fn(&dreamvm_ir::PortableModuleAtomImage, Label) -> Instruction,
) -> (DreamModule, dreamvm_ir::ModuleAtomIndex) {
    let module_identity: erly_symbols::Atom = module_name.parse().expect("valid module atom");
    let function_identity: erly_symbols::Atom = func_name.parse().expect("valid function atom");
    let mut identities = vec![module_identity.clone(), function_identity.clone()];
    for term in [&pass_val, &fail_val] {
        if let dreamvm_term::ReprView::Atom(index) = term.view()
            && !identities.contains(index.atom())
        {
            identities.push(index.atom().clone());
        }
    }
    for atom in test_atoms {
        if !identities.contains(atom.atom()) {
            identities.push(atom.atom().clone());
        }
    }
    let image = dreamvm_ir::PortableModuleAtomImage::deduplicated(identities)
        .expect("constructed module atom image");
    let module_atom = image
        .locus_of(&module_identity)
        .expect("module belongs to its image");
    let func_atom = image
        .locus_of(&function_identity)
        .expect("function belongs to its image");

    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
            arity,
        },
        Instruction::Label { n: 2 },
        test(&image, Label(4)),
        Instruction::Move {
            src: Operand::Literal(Box::new(inline_module_value_with_image(&image, &pass_val))),
            dst: Register::X(0),
        },
        Instruction::Return,
        Instruction::Label { n: 4 },
        Instruction::Move {
            src: Operand::Literal(Box::new(inline_module_value_with_image(&image, &fail_val))),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];

    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    label_offsets.insert(Label(4), 6);

    let module = DreamModule::with_defaults(
        image,
        module_atom,
        vec![FunctionIr {
            name: func_atom,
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
        |_, fail| Instruction::IsEqExact {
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
        |_, fail| Instruction::IsGe {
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
        |_, fail| Instruction::IsLt {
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
        |_, fail| Instruction::IsInteger {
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

/// Type-chunk consumer, Step 2a: an `IsInteger` whose source operand carries a
/// version-trusted proven-integer fact. The JIT elides the whole runtime test
/// (the fact twin of the lattice fast-path: guard AND its lattice flush are
/// skipped). With a TRUTHFUL fact -- an integer arg, as sound toolchain output
/// always yields -- the elided path must still match the interpreter. This
/// exercises the fact-present branch that real fixtures hit but no constructed
/// test covered; firing itself is evidenced by the dump diff in the run doc.
#[test]
fn is_integer_proven_fact_elides_and_matches_interp() {
    use dreamvm_ir::{FactBound, OperandRole, OperandTypeFact, TypeFactKind};

    let bif = BifTable::new();
    let (mut module, func) = branch_module_raw(
        "isint_fact_mod",
        "isint_fact_fn",
        1,
        Term::int(1),
        Term::int(0),
        &[],
        |_, fail| Instruction::IsInteger {
            fail,
            src: Operand::Register(Register::X(0)),
        },
    );

    // Attach a proven-small-integer fact to the IsInteger's source operand, at
    // the absolute ip the emitter will hold while walking the stream.
    let ip = module
        .instructions
        .iter()
        .position(|i| matches!(i, Instruction::IsInteger { .. }))
        .expect("module contains the IsInteger");
    module.operand_type_facts.record(
        ip,
        OperandRole::Src,
        OperandTypeFact {
            kind: TypeFactKind::SmallInteger,
            low: FactBound::Finite(0),
            high: FactBound::Finite(255),
        },
    );
    let module = activate(module);
    let func = activated_atom(&module, func);

    // Truthful fact (integer arg): the elided test must still take the pass path
    // and equal the interpreter, which ignores facts and runs the real guard.
    let r = assert_jit_matches_interp(&module, func, 1, &[Term::int(42)], &bif);
    assert_eq!(
        r,
        Term::int(1),
        "proven-integer IsInteger elides to the pass path"
    );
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
        |_, fail| Instruction::IsAtom {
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
    let bif = BifTable::new();
    let (image, [module_atom, func_atom]) = portable_atom_image(["swap_mod", "swap_fn"]);

    // L1 FuncInfo L2 Swap{X0,X1} Return  (returns X0, which is the old X1).
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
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
        image,
        module_atom,
        vec![FunctionIr {
            name: func_atom,
            arity: 2,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let func_atom = activated_atom(&module, func_atom);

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
    let bif = BifTable::new();
    let (image, [module_atom, func_atom]) = portable_atom_image(["chain_mod", "chain_fn"]);

    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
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
            b: lit!(Term::int(10)),
        },
        Instruction::Move {
            src: lit!(Term::int(1)),
            dst: Register::X(0),
        },
        Instruction::Return,
        Instruction::Label { n: 4 },
        Instruction::Move {
            src: lit!(Term::int(0)),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    label_offsets.insert(Label(4), 7);
    let module = DreamModule::with_defaults(
        image,
        module_atom,
        vec![FunctionIr {
            name: func_atom,
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let func_atom = activated_atom(&module, func_atom);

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
    Term::pid(dreamvm_term::Pid::external(pid))
}

/// Helper: build a single-arg type-test module and assert JIT == interpreter
/// across a list of `(arg, expected_pass)` cases. `expected_pass == true`
/// means the predicate holds (pass path, returns int 1).
fn assert_type_test(
    table: &AtomTable,
    bif: &BifTable,
    module_name: &str,
    func_name: &str,
    make: impl Fn(&dreamvm_ir::PortableModuleAtomImage, Label) -> Instruction,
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
        |_, fail| Instruction::IsPid {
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
        |_, fail| Instruction::IsNil {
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
        |_, fail| Instruction::IsList {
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
        |_, fail| Instruction::IsNonemptyList {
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
        |_, fail| Instruction::IsTuple {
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
        |_, fail| Instruction::IsMap {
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
        |_, fail| Instruction::IsFloat {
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
        |_, fail| Instruction::IsNumber {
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
        |_, fail| Instruction::IsBinary {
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
    Term::reference(dreamvm_term::Ref::external(
        erly_symbols::Ref::new(node, 0, &[7]).expect("valid ref"),
    ))
}

fn port_term() -> Term {
    let node = erly_symbols::Atom::known("nonode@nohost");
    Term::port(dreamvm_term::Port::external(erly_symbols::Port::new(
        node, 99, 5,
    )))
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
        old_index: 0,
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
        |_, fail| Instruction::IsReference {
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
        |_, fail| Instruction::IsPort {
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
        |_, fail| Instruction::IsFunction {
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
        |_, fail| Instruction::IsFunction2 {
            fail,
            src: Operand::Register(Register::X(0)),
            arity: lit!(Term::int(1)),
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
        |_, fail| Instruction::TestArity {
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
    let bif = BifTable::new();
    let (image, [module_atom, func_atom]) = portable_atom_image(["seltup_mod", "seltup_fn"]);
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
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
            src: lit!(Term::int(2)),
            dst: Register::X(0),
        },
        Instruction::Return,
        Instruction::Label { n: 6 },
        Instruction::Move {
            src: lit!(Term::int(3)),
            dst: Register::X(0),
        },
        Instruction::Return,
        Instruction::Label { n: 8 },
        Instruction::Move {
            src: lit!(Term::int(0)),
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
        image,
        module_atom,
        vec![FunctionIr {
            name: func_atom,
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let func_atom = activated_atom(&module, func_atom);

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
    _table: &AtomTable,
    module_name: &str,
    func_name: &str,
    op: Instruction,
) -> (
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
    dreamvm_term::AtomIndex,
) {
    let (image, [module_atom, func_atom]) = portable_atom_image([module_name, func_name]);
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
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
        image,
        module_atom,
        vec![FunctionIr {
            name: func_atom,
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let function = activated_atom(&module, func_atom);
    (module, function)
}

fn data_read_module_with_atoms<const N: usize>(
    module_name: &str,
    func_name: &str,
    operand_atoms: [&str; N],
    op: impl FnOnce(&[dreamvm_ir::ModuleAtomIndex; N]) -> Instruction,
) -> (
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
    dreamvm_term::AtomIndex,
) {
    let module_identity: erly_symbols::Atom = module_name.parse().expect("valid module atom");
    let function_identity: erly_symbols::Atom = func_name.parse().expect("valid function atom");
    let operand_identities = operand_atoms.map(|name| {
        name.parse::<erly_symbols::Atom>()
            .expect("valid operand atom")
    });
    let image = dreamvm_ir::PortableModuleAtomImage::deduplicated(
        [module_identity.clone(), function_identity.clone()]
            .into_iter()
            .chain(operand_identities.iter().cloned()),
    )
    .expect("data-read portable atom image");
    let module_atom = image.locus_of(&module_identity).expect("module locus");
    let func_atom = image.locus_of(&function_identity).expect("function locus");
    let operand_loci = operand_identities.map(|atom| {
        image
            .locus_of(&atom)
            .expect("operand belongs to portable image")
    });
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
            arity: 1,
        },
        Instruction::Label { n: 2 },
        op(&operand_loci),
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    let module = DreamModule::with_defaults(
        image,
        module_atom,
        vec![FunctionIr {
            name: func_atom,
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let function = activated_atom(&module, func_atom);
    (module, function)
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
    let bif = BifTable::new();
    let (image, [module_atom, func_atom]) = portable_atom_image(["pl_mod", "pl_fn"]);
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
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
        image,
        module_atom,
        vec![FunctionIr {
            name: func_atom,
            arity: 2,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let func_atom = activated_atom(&module, func_atom);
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
    let bif = BifTable::new();
    let (image, [module_atom, func_atom]) = portable_atom_image(["pt_mod", "pt_fn"]);
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
            arity: 2,
        },
        Instruction::Label { n: 2 },
        Instruction::PutTuple {
            dst: Register::X(0),
            elements: vec![
                Operand::Register(Register::X(0)),
                Operand::Register(Register::X(1)),
                lit!(Term::int(99)),
            ],
        },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    let module = DreamModule::with_defaults(
        image,
        module_atom,
        vec![FunctionIr {
            name: func_atom,
            arity: 2,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let func_atom = activated_atom(&module, func_atom);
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
    let (module, function) = branch_module_raw(
        "itt_mod",
        "itt_fn",
        1,
        Term::int(1),
        Term::int(0),
        std::slice::from_ref(&tag),
        |image, fail| Instruction::IsTaggedTuple {
            fail,
            src: Operand::Register(Register::X(0)),
            arity: 2,
            tag: image
                .locus_of(tag.atom())
                .expect("record tag belongs to the portable image"),
        },
    );
    let module = activate(module);
    let function = activated_atom(&module, function);
    for (arg, expected) in [
        (rec(5), true), // {rec, 5}, arity 2, tag rec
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
    ] {
        let actual = assert_jit_matches_interp(
            &module,
            function.clone(),
            1,
            std::slice::from_ref(&arg),
            &bif,
        );
        assert_eq!(actual, Term::int(i64::from(expected)));
    }
}

#[test]
fn get_map_elements_equivalence() {
    // ALL-OR-NOTHING multi-key map read. On all keys present -> X1/X2 get the
    // values, then return X1 (key a's value). On any miss / non-map -> branch to
    // fail -> return 0. Covers BOTH map reps: a small `Map` and a large
    // `HamtMap` (>32 entries).
    let bif = BifTable::new();
    let (image, [module_atom, func_atom, key_a_locus, key_b_locus]) =
        portable_atom_image(["gme_mod", "gme_fn", "a", "b"]);
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::GetMapElements {
            fail: Label(4),
            src: Operand::Register(Register::X(0)),
            pairs: vec![
                (
                    Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(key_a_locus))),
                    Register::X(1),
                ),
                (
                    Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(key_b_locus))),
                    Register::X(2),
                ),
            ],
        },
        Instruction::Move {
            src: Operand::Register(Register::X(1)),
            dst: Register::X(0),
        },
        Instruction::Return,
        Instruction::Label { n: 4 },
        Instruction::Move {
            src: lit!(Term::int(0)),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    label_offsets.insert(Label(4), 6);
    let module = DreamModule::with_defaults(
        image,
        module_atom,
        vec![FunctionIr {
            name: func_atom,
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let func_atom = activated_atom(&module, func_atom);
    let key_a = Term::atom_indexed(activated_atom(&module, key_a_locus));
    let key_b = Term::atom_indexed(activated_atom(&module, key_b_locus));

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
fn put_map_module<const N: usize>(
    module_name: &str,
    func_name: &str,
    operand_atoms: [&str; N],
    op: impl FnOnce(&[dreamvm_ir::ModuleAtomIndex; N]) -> Instruction,
) -> (
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
    dreamvm_term::AtomIndex,
    [dreamvm_term::AtomIndex; N],
) {
    let module_identity: erly_symbols::Atom = module_name.parse().expect("valid module atom");
    let function_identity: erly_symbols::Atom = func_name.parse().expect("valid function atom");
    let operand_identities = operand_atoms.map(|name| {
        name.parse::<erly_symbols::Atom>()
            .expect("valid operand atom")
    });
    let image = dreamvm_ir::PortableModuleAtomImage::deduplicated(
        [module_identity.clone(), function_identity.clone()]
            .into_iter()
            .chain(operand_identities.iter().cloned()),
    )
    .expect("put-map portable atom image");
    let module_atom = image.locus_of(&module_identity).expect("module locus");
    let func_atom = image.locus_of(&function_identity).expect("function locus");
    let operand_loci = operand_identities.map(|atom| {
        image
            .locus_of(&atom)
            .expect("operand belongs to portable image")
    });
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
            arity: 1,
        },
        Instruction::Label { n: 2 },
        op(&operand_loci),
        Instruction::Return,
        Instruction::Label { n: 4 }, // the fail target (unreached for small maps)
        Instruction::Move {
            src: lit!(Term::int(0)),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    label_offsets.insert(Label(4), 5);
    let module = DreamModule::with_defaults(
        image,
        module_atom,
        vec![FunctionIr {
            name: func_atom,
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let function = activated_atom(&module, func_atom);
    let operands = operand_loci.map(|locus| activated_atom(&module, locus));
    (module, function, operands)
}

#[test]
fn put_map_assoc_equivalence() {
    #[cfg(feature = "test-observability")]
    reset_map_update_observation();
    // Small-map assoc: {a:1, b:2} #{a => 10, c => 30} -> {a:10, b:2, c:30}. The
    // JIT-built map must equal the interpreter's (the small-Map sorted-Vec merge).
    let bif = BifTable::new();
    let (module, func, [key_a, key_b, key_c]) =
        put_map_module("pma_mod", "pma_fn", ["a", "b", "c"], |[key_a, _, key_c]| {
            Instruction::PutMapAssoc {
                fail: Label(4),
                live: 1,
                src: Operand::Register(Register::X(0)),
                dst: Register::X(0),
                pairs: vec![
                    (
                        Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(*key_a))),
                        lit!(Term::int(10)),
                    ),
                    (
                        Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(*key_c))),
                        lit!(Term::int(30)),
                    ),
                ],
            }
        });
    let key_a = Term::atom_indexed(key_a);
    let key_b = Term::atom_indexed(key_b);
    let key_c = Term::atom_indexed(key_c);
    let src = Term::map_from_pairs(vec![
        (key_a.clone(), Term::int(1)),
        (key_b.clone(), Term::int(2)),
    ]);
    let r = assert_jit_matches_interp(&module, func.clone(), 1, std::slice::from_ref(&src), &bif);
    let expected = Term::map_from_pairs(vec![
        (key_a.clone(), Term::int(10)),
        (key_b.clone(), Term::int(2)),
        (key_c.clone(), Term::int(30)),
    ]);
    assert_eq!(r, expected, "put_map_assoc updates a + inserts c");

    let non_map = Term::int(7);
    let r = assert_jit_matches_interp(&module, func, 1, std::slice::from_ref(&non_map), &bif);
    assert_eq!(
        r,
        Term::int(0),
        "a non-map assoc source deoptimizes before the fail-label result"
    );

    #[cfg(feature = "test-observability")]
    {
        let snapshot = take_map_update_observation();
        for backend in [MapUpdateBackend::Interpreter, MapUpdateBackend::Native] {
            let site = snapshot.site(backend, MapUpdateOperation::Assoc, MapUpdateSource::Flat);
            assert_eq!(site.scratch_allocations(), 0);
            assert_eq!(site.output_builder_buffers(), 1);
            assert!(site.output_builder_requested_payload_bytes() > 0);
        }
    }
}

#[test]
fn put_map_exact_equivalence() {
    #[cfg(feature = "test-observability")]
    reset_map_update_observation();
    // Small-map exact: {a:1, b:2} #{a := 10, b := 20} (both keys exist) ->
    // {a:10, b:20}. The JIT-built map must equal the interpreter's.
    let bif = BifTable::new();
    let (module, func, [key_a, key_b]) =
        put_map_module("pme_mod", "pme_fn", ["a", "b"], |[key_a, key_b]| {
            Instruction::PutMapExact {
                fail: Label(4),
                live: 1,
                src: Operand::Register(Register::X(0)),
                dst: Register::X(0),
                pairs: vec![
                    (
                        Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(*key_a))),
                        lit!(Term::int(10)),
                    ),
                    (
                        Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(*key_b))),
                        lit!(Term::int(20)),
                    ),
                ],
            }
        });
    let key_a = Term::atom_indexed(key_a);
    let key_b = Term::atom_indexed(key_b);
    let src = Term::map_from_pairs(vec![
        (key_a.clone(), Term::int(1)),
        (key_b.clone(), Term::int(2)),
    ]);
    let r = assert_jit_matches_interp(&module, func.clone(), 1, std::slice::from_ref(&src), &bif);
    let expected = Term::map_from_pairs(vec![
        (key_a.clone(), Term::int(10)),
        (key_b.clone(), Term::int(20)),
    ]);
    assert_eq!(r, expected, "put_map_exact updates both existing keys");

    let missing = Term::map_from_pairs(vec![(key_a, Term::int(1))]);
    let r = assert_jit_matches_interp(&module, func, 1, std::slice::from_ref(&missing), &bif);
    assert_eq!(
        r,
        Term::int(0),
        "a missing exact key deoptimizes before the fail-label result"
    );

    #[cfg(feature = "test-observability")]
    {
        let snapshot = take_map_update_observation();
        let interpreted = snapshot.site(
            MapUpdateBackend::Interpreter,
            MapUpdateOperation::Exact,
            MapUpdateSource::Flat,
        );
        assert_eq!(interpreted.output_builder_buffers(), 1);
        assert!(interpreted.output_builder_requested_payload_bytes() > 0);

        let native = snapshot.site(
            MapUpdateBackend::Native,
            MapUpdateOperation::Exact,
            MapUpdateSource::Flat,
        );
        assert_eq!(native.scratch_allocations(), 0);
        assert_eq!(native.output_builder_buffers(), 2);
        assert!(native.output_builder_requested_payload_bytes() > 0);
    }
}

#[test]
fn has_map_fields_equivalence() {
    // A guard: src is a map containing BOTH keys -> pass (1); a missing key or a
    // non-map -> fail (0). JIT == interp.
    let table = AtomTable::default();
    let bif = BifTable::new();
    let key_a_atom = table.intern("a").expect("a");
    let key_b_atom = table.intern("b").expect("b");
    let key_a = Term::atom_indexed(key_a_atom.clone());
    let key_b = Term::atom_indexed(key_b_atom.clone());
    let (module, func) = branch_module_raw(
        "hmf_mod",
        "hmf_fn",
        1,
        Term::int(1),
        Term::int(0),
        &[key_a_atom, key_b_atom],
        |image, fail| Instruction::HasMapFields {
            fail,
            src: Operand::Register(Register::X(0)),
            keys: vec![
                Operand::Literal(Box::new(inline_module_value_with_image(image, &key_a))),
                Operand::Literal(Box::new(inline_module_value_with_image(image, &key_b))),
            ],
        },
    );
    let module = activate(module);
    let func = activated_atom(&module, func);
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
    // The non-trivial cohort: `is_boolean` tests the exact canonical
    // `true`/`false` identities, not a single repr tag. Both pass atoms and a
    // non-boolean atom are covered.
    let table = AtomTable::default();
    let bif = BifTable::new();
    assert_type_test(
        &table,
        &bif,
        "isbool_mod",
        "isbool_fn",
        |_, fail| Instruction::IsBoolean {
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
        |_, fail| Instruction::IsBitstring {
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
    let bif = BifTable::new();
    let (image, [module_atom, func_atom]) = portable_atom_image(["chain2_mod", "chain2_fn"]);

    // L2: is_list X0 (fail -> L4); is_nonempty_list X0 (fail -> L4);
    //     Move 1 -> X0; Return
    // L4: Move 0 -> X0; Return
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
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
            src: lit!(Term::int(1)),
            dst: Register::X(0),
        },
        Instruction::Return,
        Instruction::Label { n: 4 },
        Instruction::Move {
            src: lit!(Term::int(0)),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    label_offsets.insert(Label(4), 7);
    let module = DreamModule::with_defaults(
        image,
        module_atom,
        vec![FunctionIr {
            name: func_atom,
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let func_atom = activated_atom(&module, func_atom);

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

/// Native records now JIT-compile end to end: the PURE (read / type-test)
/// opcodes AND `put_record` (record CONSTRUCTION -- the one allocating opcode).
/// This pins that a record-CONSTRUCTING function is no longer demoted to
/// interpreter-only; a Y-register operand is the only thing that deopts it. The
/// execution equivalence for the construction paths is pinned by the
/// `put_record_*_equivalence` tests below (run through interp AND JIT).
#[test]
fn record_read_and_put_record_both_compile() {
    let table = AtomTable::default();
    let bif = BifTable::new();

    // A record-READING function (`is_any_native_record`) JIT-compiles: the
    // equivalence harness asserts it is compiled (not interpreter-only) and that
    // JIT == interp for a real record instance.
    let (read_mod, read_fn) = branch_module(
        &table,
        "recread_mod",
        "recread_fn",
        1,
        Term::int(1),
        Term::int(0),
        |_, fail| Instruction::IsAnyNativeRecord {
            fail,
            src: Operand::Register(Register::X(0)),
        },
    );
    let record = record_term(
        &table,
        "recread_mod",
        "point",
        false,
        &[("x", Term::int(42))],
    );
    let r = assert_jit_matches_interp(&read_mod, read_fn, 1, std::slice::from_ref(&record), &bif);
    assert_eq!(
        r,
        Term::int(1),
        "is_any_native_record(record) -> pass (JIT-compiled)"
    );

    // A record-CONSTRUCTING function (`put_record`) now COMPILES: the alloc shim
    // is GC-safe (slot-boundary collector, same as `put_tuple`) and reuses the
    // interpreter's construction core. Compile-only check here (the value
    // equivalence is proven by the dedicated tests below).
    let (image, [module_atom, func_atom, point_atom, x_atom]) =
        portable_atom_image(["recput_mod", "recput_fn", "point", "x"]);
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
            arity: 0,
        },
        Instruction::Label { n: 2 },
        Instruction::PutRecord {
            fail: Label(0),
            live: 0,
            id: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(point_atom))),
            src: lit!(Term::nil()),
            dst: Register::X(0),
            updates: vec![(
                Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(x_atom))),
                lit!(Term::int(1)),
            )],
        },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    let put_module = DreamModule::with_defaults(
        image,
        module_atom,
        vec![FunctionIr {
            name: func_atom,
            arity: 0,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let put_module = activate(put_module);
    let func_atom = activated_atom(&put_module, func_atom);
    let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("create JitCompiler");
    let compiled = compiler.compile_function(&put_module, func_atom, 0);
    assert!(
        compiled.is_ok(),
        "a put_record-bearing function must now JIT-compile (record construction lowered)"
    );

    // A Y-register operand still deopts the construction (the shim is X-reg /
    // literal only): the pre-scan keeps such a function interpreter-only.
    let (yimage, [ymod_atom, yfn_atom, point_atom, x_atom]) =
        portable_atom_image(["recputy_mod", "recputy_fn", "point", "x"]);
    let yinstrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: ymod_atom,
            function: yfn_atom,
            arity: 0,
        },
        Instruction::Label { n: 2 },
        Instruction::PutRecord {
            fail: Label(0),
            live: 0,
            id: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(point_atom))),
            src: lit!(Term::nil()),
            dst: Register::X(0),
            // A Y-register value operand -> deopt.
            updates: vec![(
                Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(x_atom))),
                Operand::Register(Register::Y(0)),
            )],
        },
        Instruction::Return,
    ];
    let mut ylabels = dreamvm_ir::LabelOffsets::new();
    ylabels.insert(Label(1), 0);
    ylabels.insert(Label(2), 2);
    let ymodule = DreamModule::with_defaults(
        yimage,
        ymod_atom,
        vec![FunctionIr {
            name: yfn_atom,
            arity: 0,
            entry: Label(2),
        }],
        yinstrs,
        ylabels,
    );
    let ymodule = activate(ymodule);
    let yfn_atom = activated_atom(&ymodule, yfn_atom);
    let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("create JitCompiler");
    let yerr = compiler.compile_function(&ymodule, yfn_atom, 0);
    assert!(
        yerr.is_err(),
        "a put_record with a Y-register operand must be rejected (interpreter-only)"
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
    let bif = Arc::new(BifTable::new());
    // The factory reports an unavailable backend as `None` so the interpreter
    // can degrade instead of dying. This test is the Cranelift backend's own
    // equivalence check, built with `unsafe-jit`, so `None` here means the
    // backend failed to initialise on this host -- which is the thing under
    // test, not a reason to skip.
    let jit = dreamvm_jit_cranelift::leaf_jit_factory()
        .expect("the Cranelift leaf JIT must be available in its own equivalence test");
    let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());

    // A JIT-able leaf: `konst/0 -> 42` (Move literal + Return).
    let (image, [modname, konst]) = portable_atom_image(["s7_mod", "konst"]);
    let konst_instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: modname,
            function: konst,
            arity: 0,
        },
        Instruction::Label { n: 2 },
        Instruction::Move {
            src: lit!(Term::int(42)),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut konst_offsets = dreamvm_ir::LabelOffsets::new();
    konst_offsets.insert(Label(1), 0);
    konst_offsets.insert(Label(2), 2);
    let konst_module = DreamModule::with_defaults(
        image,
        modname,
        vec![FunctionIr {
            name: konst,
            arity: 0,
            entry: Label(2),
        }],
        konst_instrs,
        konst_offsets,
    );
    let konst_module = activate(konst_module);
    let konst = activated_atom(&konst_module, konst);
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
            jit.try_call(
                &konst_module,
                &konst,
                0,
                &mut x_regs,
                &bif,
                &mut fcalls,
                false,
                Some(&konst_module),
                &epoch,
                None,
            ),
            dreamvm_interp::LeafJitOutcome::NotCompiled
        ),
        "the hotness gate must not compile a cold leaf on its first call (NotCompiled)"
    );
    let mut hot_result = None;
    for _ in 0..64 {
        if let dreamvm_interp::LeafJitOutcome::Ran(r) = jit.try_call(
            &konst_module,
            &konst,
            0,
            &mut x_regs,
            &bif,
            &mut fcalls,
            false,
            Some(&konst_module),
            &epoch,
            None,
        ) {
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
    let (image, [modname, caller]) = portable_atom_image(["s7_mod", "caller"]);
    let caller_instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: modname,
            function: caller,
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
        image,
        modname,
        vec![FunctionIr {
            name: caller,
            arity: 0,
            entry: Label(2),
        }],
        caller_instrs,
        caller_offsets,
    );
    let caller_module = activate(caller_module);
    let caller = activated_atom(&caller_module, caller);
    // A non-leaf is NotCompiled (cold) until the hotness gate trips, THEN
    // compilation fails and it is declined as InterpreterOnly (permanent) -- the
    // signal the interpreter caches to stop re-asking. It must NEVER run natively.
    let mut became_interp_only = false;
    for _ in 0..64 {
        match jit.try_call(
            &caller_module,
            &caller,
            0,
            &mut x_regs,
            &bif,
            &mut fcalls,
            false,
            Some(&caller_module),
            &epoch,
            None,
        ) {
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
            dreamvm_interp::LeafJitOutcome::NativeRecursionYield { .. } => {
                panic!("native recursion yield is disabled for this hook test")
            }
            dreamvm_interp::LeafJitOutcome::ProcessExit { .. } => {
                panic!("a non-leaf (never compiled) must never take a process exit")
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
    let bif = BifTable::new();
    let (image, [modname, main, leaf]) =
        portable_atom_image(["s7_live", "s7_live_main", "s7_live_leaf"]);

    // main/0: call leaf/0; return its result. leaf/0: return 42 (JIT-able).
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: modname,
            function: main,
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
            module: modname,
            function: leaf,
            arity: 0,
        },
        Instruction::Label { n: 4 },
        Instruction::Move {
            src: lit!(Term::int(42)),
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
        image,
        modname,
        vec![
            FunctionIr {
                name: main,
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
    let module = activate(module);
    let main = activated_atom(&module, main);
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
    portable_atoms!(image; m, head, leaf);

    let instrs = vec![
        // head/2: call leaf/2 (args already in X0,X1), return its result.
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: m,
            function: head,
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
            module: m,
            function: leaf,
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
        image,
        m,
        vec![
            FunctionIr {
                name: head,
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
    let module = activate(module);
    let head = activated_atom(&module, head);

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
    portable_atoms!(image; m, head, leaf);

    let instrs = vec![
        // head/2(a,b): save a in Y0; call leaf; restore a; return [a | leaf].
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: m,
            function: head,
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
            module: m,
            function: leaf,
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
        image,
        m,
        vec![
            FunctionIr {
                name: head,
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
    let module = activate(module);
    let head = activated_atom(&module, head);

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
    portable_atoms!(image; m, outer, mid, inner);

    let instrs = vec![
        // outer/1: call mid/1; return.
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: m,
            function: outer,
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
            module: m,
            function: mid,
            arity: 1,
        },
        Instruction::Label { n: 4 },
        Instruction::PutList {
            head: Operand::Register(Register::X(0)),
            tail: lit!(Term::nil()),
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
            module: m,
            function: inner,
            arity: 1,
        },
        Instruction::Label { n: 6 },
        Instruction::PutList {
            head: Operand::Register(Register::X(0)),
            tail: lit!(Term::nil()),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let module = DreamModule::with_defaults(
        image,
        m,
        vec![
            FunctionIr {
                name: outer,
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
    let module = activate(module);
    let outer = activated_atom(&module, outer);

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
    let key_existing_atom = table.intern("x1").expect("x1");
    let key_new_atom = table.intern("new_key").expect("new_key");
    let key_existing = Term::atom_indexed(key_existing_atom.clone());
    let key_new = Term::atom_indexed(key_new_atom.clone());
    portable_atoms!(image; m, head, leaf, key_new_atom);

    let instrs = vec![
        // head/1(m): call leaf/1; return.
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: m,
            function: head,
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
            module: m,
            function: leaf,
            arity: 1,
        },
        Instruction::Label { n: 4 },
        Instruction::PutMapAssoc {
            fail: Label(0),
            live: 1,
            src: Operand::Register(Register::X(0)),
            dst: Register::X(0),
            pairs: vec![(
                Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(key_new_atom))),
                lit!(Term::int(99)),
            )],
        },
        Instruction::Return,
    ];
    let module = DreamModule::with_defaults(
        image,
        m,
        vec![
            FunctionIr {
                name: head,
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
    let module = activate(module);
    let head = activated_atom(&module, head);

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
    portable_atoms!(image; m, rec, done);

    // rec/1(list): if [] -> return `done`; else tl -> X0, recurse.
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: m,
            function: rec,
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::IsNil {
            fail: Label(4),
            src: Operand::Register(Register::X(0)),
        },
        Instruction::Move {
            src: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(done))),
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
        image,
        m,
        vec![FunctionIr {
            name: rec,
            arity: 1,
            entry: Label(2),
        }],
        instrs.clone(),
        offsets_by_scan(&instrs),
    );
    let module = activate(module);
    let rec = activated_atom(&module, rec);
    let done = activated_atom(&module, done);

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
        !cache.is_interpreter_only(module.module(), &rec, 1),
        "a self-recursive head compiles in recursion mode, not interpreter-only"
    );
    let compiled = cache
        .get_compiled(module.module(), &rec, 1)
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
    portable_atoms!(image; m, head, bad);

    let instrs = vec![
        // head/1: call bad/1; return.
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: m,
            function: head,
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
            module: m,
            function: bad,
            arity: 1,
        },
        Instruction::Label { n: 4 },
        Instruction::Jump { label: Label(6) },
        Instruction::Label { n: 6 },
        Instruction::Return,
    ];
    let module = DreamModule::with_defaults(
        image,
        m,
        vec![
            FunctionIr {
                name: head,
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
    let module = activate(module);
    let head = activated_atom(&module, head);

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
        cache.is_interpreter_only(module.module(), &head, 1),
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
    portable_atoms!(image; m, head, leaf);

    let instrs = vec![
        // head/1: leaf(x); leaf(result); return. leaf is called twice -> native.
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: m,
            function: head,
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
            module: m,
            function: leaf,
            arity: 1,
        },
        Instruction::Label { n: 4 },
        Instruction::PutList {
            head: Operand::Register(Register::X(0)),
            tail: lit!(Term::nil()),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let module = DreamModule::with_defaults(
        image,
        m,
        vec![
            FunctionIr {
                name: head,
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
    let module = activate(module);
    let head = activated_atom(&module, head);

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
    let key_existing_atom = table.intern("x1").expect("x1");
    let key_new_atom = table.intern("nk").expect("nk");
    let key_existing = Term::atom_indexed(key_existing_atom.clone());
    let key_new = Term::atom_indexed(key_new_atom.clone());
    portable_atoms!(image; m, head, leaf, key_new_atom);

    let instrs = vec![
        // head/1(m): leaf(m); leaf(result); return. leaf called twice -> native.
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: m,
            function: head,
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
            module: m,
            function: leaf,
            arity: 1,
        },
        Instruction::Label { n: 4 },
        Instruction::PutMapAssoc {
            fail: Label(0),
            live: 1,
            src: Operand::Register(Register::X(0)),
            dst: Register::X(0),
            pairs: vec![(
                Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(key_new_atom))),
                lit!(Term::int(99)),
            )],
        },
        Instruction::Return,
    ];
    let module = DreamModule::with_defaults(
        image,
        m,
        vec![
            FunctionIr {
                name: head,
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
    let module = activate(module);
    let head = activated_atom(&module, head);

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
    let bif = BifTable::new();
    let plus2 = bif
        .lookup("erlang", "+", 2)
        .expect("erlang:+/2 is a registered BIF");

    let (image, [module_atom, func_atom]) = portable_atom_image(["yop_mod", "yadd"]);
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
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
            b: lit!(Term::int(1)),
            dst: Register::X(0),
        },
        Instruction::Deallocate { n: 1 },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    let module = DreamModule::with_defaults(
        image,
        module_atom,
        vec![FunctionIr {
            name: func_atom,
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let func_atom = activated_atom(&module, func_atom);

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

// ---------------------------------------------------------------------------
// Native-record READ / type-test opcodes (OTP 29 typed records).
//
// The interpreter ships real native records (`Term::native_record` /
// `as_native_record` / `NativeRecord::field`). The JIT lowers the PURE
// (non-allocating) record opcodes -- `is_any_native_record` (186),
// `is_native_record` (187), `get_record_elements` (188),
// `is_record_accessible` (190), `get_record_field` (191) -- to shims that read
// the record instance via those SAME accessors, so JIT == interp is the oracle.
// `put_record` (189) CONSTRUCTS a record (allocates) and stays on the DEOPT
// path; a record-constructing function remains interpreter-only.
//
// Each test builds a real `NativeRecord` term and runs the constructed IR
// through BOTH the interpreter and `run_or_interpret`. Under `--features
// unsafe-jit` the second path executes native JIT'd code, so the assertion is a
// genuine interp-vs-JIT differential over the record read/match lowering.
// ---------------------------------------------------------------------------

/// Build a real native-record term via the same `dreamvm-term` constructor the
/// interpreter uses (`Term::native_record`). `fields` are `(field_name, value)`.
fn record_term(
    table: &AtomTable,
    module: &str,
    name: &str,
    is_exported: bool,
    fields: &[(&str, Term)],
) -> Term {
    let fields = fields
        .iter()
        .map(|(k, v)| (table.intern(k).expect("intern field"), v.clone()))
        .collect();
    Term::native_record(dreamvm_term::NativeRecord {
        module: table.intern(module).expect("intern record module"),
        name: table.intern(name).expect("intern record name"),
        is_exported,
        fields,
    })
}

#[test]
fn is_any_native_record_equivalence() {
    // A guard: a native record takes the pass path; a tuple / non-record takes
    // fail. JIT == interp (mirrors `op_is_any_native_record`).
    let table = AtomTable::default();
    let bif = BifTable::new();
    let rec = record_term(&table, "m", "point", true, &[("x", Term::int(1))]);
    assert_type_test(
        &table,
        &bif,
        "ianr_mod",
        "ianr_fn",
        |_, fail| Instruction::IsAnyNativeRecord {
            fail,
            src: Operand::Register(Register::X(0)),
        },
        &[
            (rec, true),
            // A plain tuple shaped like a classic record is NOT a native record.
            (
                Term::tuple(vec![atom_term(&table, "point"), Term::int(1)]),
                false,
            ),
            (Term::int(7), false),
            (atom_term(&table, "point"), false),
        ],
    );
}

#[test]
fn is_native_record_equivalence() {
    // A guard: `rec` must be the native record `name` from `module`. A matching
    // record passes; a record with a different name, a record from a different
    // module, and a non-record all fail. JIT == interp
    // (mirrors `op_is_native_record`). module/name are atom literals.
    let table = AtomTable::default();
    let bif = BifTable::new();
    let module_identity = table.intern("m").expect("record module");
    let name_identity = table.intern("point").expect("record name");
    let (module, func) = branch_module_raw(
        "inr_mod",
        "inr_fn",
        1,
        Term::int(1),
        Term::int(0),
        &[module_identity, name_identity],
        |image, fail| Instruction::IsNativeRecord {
            fail,
            rec: Operand::Register(Register::X(0)),
            module: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(
                image
                    .locus_of(&"m".parse().expect("record module atom"))
                    .expect("module literal locus"),
            ))),
            name: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(
                image
                    .locus_of(&"point".parse().expect("record name atom"))
                    .expect("name literal locus"),
            ))),
        },
    );
    let module = activate(module);
    let func = activated_atom(&module, func);

    let good = record_term(&table, "m", "point", true, &[("x", Term::int(1))]);
    let wrong_name = record_term(&table, "m", "circle", true, &[("r", Term::int(2))]);
    let wrong_module = record_term(&table, "other", "point", true, &[("x", Term::int(1))]);
    for (arg, want) in [
        (good, 1),
        (wrong_name, 0),
        (wrong_module, 0),
        (Term::int(7), 0),
    ] {
        let r =
            assert_jit_matches_interp(&module, func.clone(), 1, std::slice::from_ref(&arg), &bif);
        assert_eq!(r, Term::int(want), "is_native_record arg {arg:?}");
    }
}

#[test]
fn get_record_elements_equivalence() {
    // ALL-OR-NOTHING multi-field read: fields a + b into X1 + X2, then return X1.
    // A record with both fields present -> a's value. A record missing a field,
    // and a non-record, both branch to fail -> 0. JIT == interp
    // (mirrors `op_get_record_elements`).
    let table = AtomTable::default();
    let bif = BifTable::new();
    let (image, [module_atom, func_atom, field_a, field_b]) =
        portable_atom_image(["gre_mod", "gre_fn", "a", "b"]);
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::GetRecordElements {
            fail: Label(4),
            rec: Operand::Register(Register::X(0)),
            elements: vec![
                (
                    Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(field_a))),
                    Register::X(1),
                ),
                (
                    Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(field_b))),
                    Register::X(2),
                ),
            ],
        },
        Instruction::Move {
            src: Operand::Register(Register::X(1)),
            dst: Register::X(0),
        },
        Instruction::Return,
        Instruction::Label { n: 4 },
        Instruction::Move {
            src: lit!(Term::int(0)),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    label_offsets.insert(Label(4), 6);
    let module = DreamModule::with_defaults(
        image,
        module_atom,
        vec![FunctionIr {
            name: func_atom,
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let func_atom = activated_atom(&module, func_atom);

    // Both fields present -> a's value (10).
    let full = record_term(
        &table,
        "m",
        "point",
        true,
        &[("a", Term::int(10)), ("b", Term::int(20))],
    );
    let r = assert_jit_matches_interp(
        &module,
        func_atom.clone(),
        1,
        std::slice::from_ref(&full),
        &bif,
    );
    assert_eq!(r, Term::int(10), "both fields present -> a's value");

    // Missing field b -> fail -> 0.
    let partial = record_term(&table, "m", "point", true, &[("a", Term::int(10))]);
    let r = assert_jit_matches_interp(
        &module,
        func_atom.clone(),
        1,
        std::slice::from_ref(&partial),
        &bif,
    );
    assert_eq!(r, Term::int(0), "missing field -> fail");

    // Non-record -> fail -> 0.
    let r = assert_jit_matches_interp(
        &module,
        func_atom,
        1,
        std::slice::from_ref(&Term::int(7)),
        &bif,
    );
    assert_eq!(r, Term::int(0), "non-record -> fail");
}

#[test]
fn is_record_accessible_equivalence() {
    // A visibility guard. scope == `external`: accessible iff exported. Wildcard
    // scope (the executing module name): accessible iff exported OR defined in
    // the current module. JIT == interp (mirrors `op_is_record_accessible`; the
    // current-module name is read from JitFrame, which is the module the harness
    // runs, here "irac_mod").
    let table = AtomTable::default();
    let bif = BifTable::new();

    // external scope: exported record passes, non-exported fails.
    let external = table.intern("external").expect("external scope");
    let (m_ext, f_ext) = branch_module_raw(
        "irac_mod",
        "irac_ext",
        1,
        Term::int(1),
        Term::int(0),
        std::slice::from_ref(&external),
        |image, fail| Instruction::IsRecordAccessible {
            fail,
            rec: Operand::Register(Register::X(0)),
            scope: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(
                image
                    .locus_of(external.atom())
                    .expect("external scope locus"),
            ))),
        },
    );
    let m_ext = activate(m_ext);
    let f_ext = activated_atom(&m_ext, f_ext);
    let exported = record_term(&table, "irac_mod", "point", true, &[("x", Term::int(1))]);
    let hidden = record_term(&table, "irac_mod", "point", false, &[("x", Term::int(1))]);
    let r = assert_jit_matches_interp(
        &m_ext,
        f_ext.clone(),
        1,
        std::slice::from_ref(&exported),
        &bif,
    );
    assert_eq!(r, Term::int(1), "external + exported -> accessible");
    let r = assert_jit_matches_interp(
        &m_ext,
        f_ext.clone(),
        1,
        std::slice::from_ref(&hidden),
        &bif,
    );
    assert_eq!(r, Term::int(0), "external + non-exported -> not accessible");
    let r = assert_jit_matches_interp(&m_ext, f_ext, 1, std::slice::from_ref(&Term::int(7)), &bif);
    assert_eq!(r, Term::int(0), "external + non-record -> not accessible");

    // Wildcard scope (the executing module name): a non-exported record DEFINED
    // in the current module ("irac_mod") is accessible; one from another module
    // is not.
    let wildcard = table.intern("irac_mod").expect("wildcard scope");
    let (m_wild, f_wild) = branch_module_raw(
        "irac_mod",
        "irac_wild",
        1,
        Term::int(1),
        Term::int(0),
        std::slice::from_ref(&wildcard),
        |image, fail| Instruction::IsRecordAccessible {
            fail,
            rec: Operand::Register(Register::X(0)),
            scope: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(
                image
                    .locus_of(wildcard.atom())
                    .expect("wildcard scope locus"),
            ))),
        },
    );
    let m_wild = activate(m_wild);
    let f_wild = activated_atom(&m_wild, f_wild);
    let same_mod = record_term(&table, "irac_mod", "point", false, &[("x", Term::int(1))]);
    let foreign = record_term(&table, "other_mod", "point", false, &[("x", Term::int(1))]);
    let r = assert_jit_matches_interp(
        &m_wild,
        f_wild.clone(),
        1,
        std::slice::from_ref(&same_mod),
        &bif,
    );
    assert_eq!(
        r,
        Term::int(1),
        "wildcard + same-module (non-exported) -> accessible"
    );
    let r = assert_jit_matches_interp(&m_wild, f_wild, 1, std::slice::from_ref(&foreign), &bif);
    assert_eq!(
        r,
        Term::int(0),
        "wildcard + foreign non-exported -> not accessible"
    );
}

#[test]
fn get_record_field_success_equivalence() {
    // Single-field read (body context, `fail == NO_FAIL`): `X0 = rec.x` where the
    // id is the local record-name atom. On clean success the JIT writes dst; the
    // result must equal the interpreter's `op_get_record_field`.
    let table = AtomTable::default();
    let bif = BifTable::new();
    let (module, func) =
        data_read_module_with_atoms("grf_mod", "grf_fn", ["point", "x"], |[point, x]| {
            Instruction::GetRecordField {
                fail: Label(0), // NO_FAIL: body context
                rec: Operand::Register(Register::X(0)),
                id: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(*point))),
                field: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(*x))),
                dst: Register::X(0),
            }
        });
    let rec = record_term(
        &table,
        "grf_mod",
        "point",
        true,
        &[("x", Term::int(42)), ("y", Term::int(7))],
    );
    let r = assert_jit_matches_interp(&module, func, 1, std::slice::from_ref(&rec), &bif);
    assert_eq!(r, Term::int(42), "get_record_field reads point.x");
}

#[test]
fn get_record_field_guard_fail_deopts_to_interp() {
    // Guard context (real `fail` label): on an id/name mismatch the JIT shim
    // returns the deopt sentinel; the whole function re-runs in the interpreter,
    // which branches to `fail`. So JIT == interp on BOTH the match (returns the
    // field) and the mismatch (branches to fail -> 0) paths.
    //   L2 get_record_field{fail->L4, rec=X0, id=point, field=x, dst=X1}
    //      Move X1 -> X0; Return
    //   L4 Move 0 -> X0; Return
    let table = AtomTable::default();
    let bif = BifTable::new();
    let (image, [module_atom, func_atom, point_atom, x_atom]) =
        portable_atom_image(["grfg_mod", "grfg_fn", "point", "x"]);
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::GetRecordField {
            fail: Label(4),
            rec: Operand::Register(Register::X(0)),
            id: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(point_atom))),
            field: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(x_atom))),
            dst: Register::X(1),
        },
        Instruction::Move {
            src: Operand::Register(Register::X(1)),
            dst: Register::X(0),
        },
        Instruction::Return,
        Instruction::Label { n: 4 },
        Instruction::Move {
            src: lit!(Term::int(0)),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    label_offsets.insert(Label(4), 6);
    let module = DreamModule::with_defaults(
        image,
        module_atom,
        vec![FunctionIr {
            name: func_atom,
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let func_atom = activated_atom(&module, func_atom);

    // Matching record name -> reads x (42).
    let good = record_term(&table, "grfg_mod", "point", true, &[("x", Term::int(42))]);
    let r = assert_jit_matches_interp(
        &module,
        func_atom.clone(),
        1,
        std::slice::from_ref(&good),
        &bif,
    );
    assert_eq!(r, Term::int(42), "matching id -> reads point.x");

    // Wrong record name -> id mismatch -> JIT deopts -> interp branches to fail -> 0.
    let wrong = record_term(&table, "grfg_mod", "circle", true, &[("x", Term::int(42))]);
    let r = assert_jit_matches_interp(
        &module,
        func_atom.clone(),
        1,
        std::slice::from_ref(&wrong),
        &bif,
    );
    assert_eq!(r, Term::int(0), "id mismatch -> deopt -> branch to fail");

    // Non-record -> deopt -> interp branches to fail -> 0.
    let r = assert_jit_matches_interp(
        &module,
        func_atom,
        1,
        std::slice::from_ref(&Term::int(7)),
        &bif,
    );
    assert_eq!(r, Term::int(0), "non-record -> deopt -> branch to fail");
}

// ---------------------------------------------------------------------------
// `put_record` (opcode 189) -- record CONSTRUCTION, the one ALLOCATING native-
// record opcode. The alloc shim builds the instance through the interpreter's
// OWN construction core (`build_created_record` / `build_updated_record`) and
// writes `Term::native_record` into the SAME slot-collected arena `put_tuple`
// uses, so it is GC-safe for the identical slot-boundary reason. These tests
// run a record-CONSTRUCTING fixture through BOTH the interpreter and
// `run_or_interpret`; under `--features unsafe-jit` the second path executes
// native JIT'd code, so the assertion is a genuine interp-vs-JIT differential
// over the construction lowering. The `create_then_read_back` test additionally
// READS the freshly-constructed record in the SAME JIT region (a subsequent
// `get_record_field`), proving the allocated record is a valid, usable term the
// collector will trace as a normal root the next slot boundary.
//
// GC coverage: DREAM's collector runs ONLY at slot boundaries, never mid-
// instruction, and a JIT leaf returns before the next boundary -- so a mid-shim
// collection cannot occur by construction (exactly why the alloc leaf is sound).
// Run under both GC configs: the moving default AND `dreamvm-term/unsafe-arena`.
// ---------------------------------------------------------------------------

/// The `point` record definition used by the construction tests: field `x` is
/// mandatory (no default -> `novalue` if unset) and `y` defaults to `7`.
fn point_record_def(image: &dreamvm_ir::PortableModuleAtomImage) -> dreamvm_ir::RecordDef {
    let point: erly_symbols::Atom = "point".parse().expect("point atom");
    let x: erly_symbols::Atom = "x".parse().expect("x atom");
    let y: erly_symbols::Atom = "y".parse().expect("y atom");
    dreamvm_ir::RecordDef {
        name: image.locus_of(&point).expect("point belongs to image"),
        is_exported: false,
        fields: vec![
            dreamvm_ir::RecordFieldDef {
                name: image.locus_of(&x).expect("x belongs to image"),
                default: None,
            },
            dreamvm_ir::RecordFieldDef {
                name: image.locus_of(&y).expect("y belongs to image"),
                default: Some(dreamvm_ir::ModuleValue::Small(7)),
            },
        ],
    }
}

#[test]
fn put_record_create_equivalence() {
    // CREATE path (`src == nil`): build `#point{x = X0, y = <default 7>}` and
    // return it. JIT == interp over the FULL record value (module/name/fields).
    let table = AtomTable::default();
    let bif = BifTable::new();
    let (image, [module_atom, func_atom, point_atom, x_atom, _]) =
        portable_atom_image(["prc_mod", "prc_fn", "point", "x", "y"]);
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::PutRecord {
            fail: Label(0),
            live: 1,
            id: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(point_atom))),
            src: lit!(Term::nil()),
            dst: Register::X(1),
            updates: vec![(
                Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(x_atom))),
                Operand::Register(Register::X(0)),
            )],
        },
        Instruction::Move {
            src: Operand::Register(Register::X(1)),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    let mut module = DreamModule::with_defaults(
        image.clone(),
        module_atom,
        vec![FunctionIr {
            name: func_atom,
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    module.records = vec![point_record_def(&image)];
    let module = activate(module);
    let func_atom = activated_atom(&module, func_atom);

    let r = assert_jit_matches_interp(&module, func_atom, 1, &[Term::int(99)], &bif);
    let rec = r
        .as_native_record()
        .expect("result must be a native record");
    assert_eq!(rec.name, table.intern("point").unwrap(), "record name");
    assert_eq!(
        rec.field(&table.intern("x").unwrap()),
        Some(&Term::int(99)),
        "x = supplied value"
    );
    assert_eq!(
        rec.field(&table.intern("y").unwrap()),
        Some(&Term::int(7)),
        "y = default 7"
    );
}

#[test]
fn put_record_create_then_read_back_equivalence() {
    // Use-after-construct in ONE JIT region: build `#point{x = X0}` then READ the
    // defaulted `y` field back with `get_record_field`, returning it. If the
    // freshly-allocated record were malformed/dangling, the in-region read would
    // diverge from the interpreter. JIT == interp -> the record is a valid,
    // traceable arena term the instant after construction.
    let bif = BifTable::new();
    let (image, [module_atom, func_atom, point_atom, x_atom, y_atom]) =
        portable_atom_image(["prcr_mod", "prcr_fn", "point", "x", "y"]);
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::PutRecord {
            fail: Label(0),
            live: 1,
            id: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(point_atom))),
            src: lit!(Term::nil()),
            dst: Register::X(1),
            updates: vec![(
                Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(x_atom))),
                Operand::Register(Register::X(0)),
            )],
        },
        Instruction::GetRecordField {
            fail: Label(0), // body context
            rec: Operand::Register(Register::X(1)),
            id: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(point_atom))),
            field: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(y_atom))),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    let mut module = DreamModule::with_defaults(
        image.clone(),
        module_atom,
        vec![FunctionIr {
            name: func_atom,
            arity: 1,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    module.records = vec![point_record_def(&image)];
    let module = activate(module);
    let func_atom = activated_atom(&module, func_atom);

    let r = assert_jit_matches_interp(&module, func_atom, 1, &[Term::int(5)], &bif);
    assert_eq!(
        r,
        Term::int(7),
        "read back the defaulted y from the new record"
    );
}

#[test]
fn put_record_update_equivalence() {
    // UPDATE path (`src` holds a record): copy `X0` applying `x = X1`, return the
    // new instance. The source is self-describing (no RecordDef needed). JIT ==
    // interp over the full updated record (x replaced, y preserved).
    let table = AtomTable::default();
    let bif = BifTable::new();
    let (image, [module_atom, func_atom, point_atom, x_atom]) =
        portable_atom_image(["pru_mod", "pru_fn", "point", "x"]);
    let instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom,
            function: func_atom,
            arity: 2,
        },
        Instruction::Label { n: 2 },
        Instruction::PutRecord {
            fail: Label(0),
            live: 2,
            id: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(point_atom))),
            src: Operand::Register(Register::X(0)),
            dst: Register::X(2),
            updates: vec![(
                Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(x_atom))),
                Operand::Register(Register::X(1)),
            )],
        },
        Instruction::Move {
            src: Operand::Register(Register::X(2)),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 2);
    let module = DreamModule::with_defaults(
        image,
        module_atom,
        vec![FunctionIr {
            name: func_atom,
            arity: 2,
            entry: Label(2),
        }],
        instrs,
        label_offsets,
    );
    let module = activate(module);
    let func_atom = activated_atom(&module, func_atom);

    let src = record_term(
        &table,
        "pru_mod",
        "point",
        false,
        &[("x", Term::int(1)), ("y", Term::int(2))],
    );
    let r = assert_jit_matches_interp(&module, func_atom, 2, &[src, Term::int(42)], &bif);
    let rec = r
        .as_native_record()
        .expect("result must be a native record");
    assert_eq!(
        rec.field(&table.intern("x").unwrap()),
        Some(&Term::int(42)),
        "x updated to 42"
    );
    assert_eq!(
        rec.field(&table.intern("y").unwrap()),
        Some(&Term::int(2)),
        "y preserved"
    );
}

// ---------------------------------------------------------------------------
// `erlang:is_record/1,2` -- these are guard BIFs that read the record instance;
// they already lower via the generic Bif1 / Bif2 dispatch (they dispatch the
// real BIF through the BifTable, which reads native records). These tests pin
// JIT == interp for record inputs so the claim is verified, not assumed.
// `erlang:is_record/3` is a `Bif3`, which the Tier-1 JIT does not lower at all
// (no `shim_bif3` / no codegen arm); it stays on the interpreter deopt path --
// see the crate scope doc note. (In practice the compiler inlines is_record/3
// guards to primitive tuple tests, so a surviving Bif3 call is rare.)
// ---------------------------------------------------------------------------

#[test]
fn is_record_bif1_equivalence() {
    // `X0 = erlang:is_record(X0)` -- true iff X0 is a native record.
    let table = AtomTable::default();
    let bif = BifTable::new();
    let is_record_1 = bif
        .lookup("erlang", "is_record", 1)
        .expect("erlang:is_record/1 is a registered BIF");
    let (module, func) = data_read_module(
        &table,
        "isr1_mod",
        "isr1_fn",
        Instruction::Bif1 {
            fail: Label(0),
            bif: is_record_1,
            a: Operand::Register(Register::X(0)),
            dst: Register::X(0),
        },
    );
    let rec = record_term(&table, "m", "point", true, &[("x", Term::int(1))]);
    let r = assert_jit_matches_interp(&module, func.clone(), 1, std::slice::from_ref(&rec), &bif);
    assert_eq!(r, atom_term(&table, "true"), "is_record(record) -> true");
    let not_rec = Term::tuple(vec![atom_term(&table, "point"), Term::int(1)]);
    let r = assert_jit_matches_interp(&module, func, 1, std::slice::from_ref(&not_rec), &bif);
    assert_eq!(r, atom_term(&table, "false"), "is_record(tuple) -> false");
}

#[test]
fn is_record_bif2_equivalence() {
    // `X0 = erlang:is_record(X0, point)` -- true for a native record named
    // `point`, OR a classic tuple record `{point, ...}`. A record with a
    // different name -> false.
    let table = AtomTable::default();
    let bif = BifTable::new();
    let is_record_2 = bif
        .lookup("erlang", "is_record", 2)
        .expect("erlang:is_record/2 is a registered BIF");
    let (module, func) =
        data_read_module_with_atoms("isr2_mod", "isr2_fn", ["point"], |[point]| {
            Instruction::Bif2 {
                fail: Label(0),
                bif: is_record_2,
                a: Operand::Register(Register::X(0)),
                b: Operand::Literal(Box::new(dreamvm_ir::ModuleValue::Atom(*point))),
                dst: Register::X(0),
            }
        });
    let rec = record_term(&table, "m", "point", true, &[("x", Term::int(1))]);
    let r = assert_jit_matches_interp(&module, func.clone(), 1, std::slice::from_ref(&rec), &bif);
    assert_eq!(
        r,
        atom_term(&table, "true"),
        "is_record(record, point) -> true"
    );
    // Classic tuple record {point, 1} also matches the /2 weak test.
    let tuple_rec = Term::tuple(vec![atom_term(&table, "point"), Term::int(1)]);
    let r = assert_jit_matches_interp(
        &module,
        func.clone(),
        1,
        std::slice::from_ref(&tuple_rec),
        &bif,
    );
    assert_eq!(
        r,
        atom_term(&table, "true"),
        "is_record({{point,1}}, point) -> true"
    );
    // A native record with a different name -> false.
    let other = record_term(&table, "m", "circle", true, &[("r", Term::int(1))]);
    let r = assert_jit_matches_interp(&module, func, 1, std::slice::from_ref(&other), &bif);
    assert_eq!(
        r,
        atom_term(&table, "false"),
        "is_record(circle, point) -> false"
    );
}

// ---------------------------------------------------------------------------
// Same-module inter-function TAIL calls (`CallOnly`) staying in compiled code
// ---------------------------------------------------------------------------
//
// These pin the lane/jit-interfn-inline capability: a local tail call
// (`call_only`) to a same-module, JIT-compilable target lowers to a native
// JIT->JIT call over the shared frame (status returned directly) instead of
// deopting the whole caller to the interpreter. The differential oracle is the
// interpreter (JIT output == interp output); each positive test ALSO asserts the
// caller actually compiled (not interpreter-only), so a regression that stops a
// tail call from staying in JIT surfaces as a failed cache-state assertion, not
// a silent fall-back to interp-vs-interp.
//
// What stays on DEOPT (asserted by the negative test): mutual/cyclic tail
// recursion -- the acyclicity guard (`native_callable`) rejects a tail cycle,
// which would native-recurse unbounded and never charge/yield reductions.

/// Assemble a multi-function constructed-IR module. Function `i` gets info label
/// `2i+1` and entry label `2i+2` (`entry(i)`), matching the BEAM convention
/// (entry is the label AFTER `FuncInfo`). `bodies` receives the entry-label
/// resolver so a body can tail-call / call a sibling by index.
fn build_multi_module(
    atoms: &AtomTable,
    module_name: &str,
    funcs: &[(&str, u32)],
    bodies: impl Fn(&dyn Fn(usize) -> Label) -> Vec<Vec<Instruction>>,
) -> (
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
    Vec<dreamvm_term::AtomIndex>,
) {
    build_multi_module_with_atoms(atoms, module_name, funcs, &[], |_, entry| bodies(entry))
}

fn build_multi_module_with_atoms(
    _atoms: &AtomTable,
    module_name: &str,
    funcs: &[(&str, u32)],
    extra_atoms: &[&str],
    bodies: impl Fn(
        &dreamvm_ir::PortableModuleAtomImage,
        &dyn Fn(usize) -> Label,
    ) -> Vec<Vec<Instruction>>,
) -> (
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
    Vec<dreamvm_term::AtomIndex>,
) {
    let module_identity: erly_symbols::Atom = module_name.parse().expect("valid module atom");
    let func_identities: Vec<erly_symbols::Atom> = funcs
        .iter()
        .map(|(name, _)| name.parse().expect("valid function atom"))
        .collect();
    let image = dreamvm_ir::PortableModuleAtomImage::deduplicated(
        std::iter::once(module_identity.clone())
            .chain(func_identities.iter().cloned())
            .chain(
                extra_atoms
                    .iter()
                    .map(|name| name.parse().expect("valid operand atom")),
            ),
    )
    .expect("multi-function portable atom image");
    let module_atom = image.locus_of(&module_identity).expect("module locus");
    let func_atoms: Vec<_> = func_identities
        .iter()
        .map(|atom| image.locus_of(atom).expect("function locus"))
        .collect();
    let entry = |i: usize| Label((2 * i + 2) as u32);
    let bodies_v = bodies(&image, &entry);
    assert_eq!(bodies_v.len(), funcs.len(), "one body per function");

    let mut instrs: Vec<Instruction> = Vec::new();
    let mut offsets = dreamvm_ir::LabelOffsets::new();
    let mut func_irs: Vec<FunctionIr> = Vec::new();
    for (i, ((_, arity), body)) in funcs.iter().zip(bodies_v).enumerate() {
        let info_l = Label((2 * i + 1) as u32);
        let entry_l = entry(i);
        offsets.insert(info_l, instrs.len());
        instrs.push(Instruction::Label { n: info_l.0 });
        instrs.push(Instruction::FuncInfo {
            module: module_atom,
            function: func_atoms[i],
            arity: *arity,
        });
        offsets.insert(entry_l, instrs.len());
        instrs.push(Instruction::Label { n: entry_l.0 });
        // Register every in-body label (e.g. intra-function branch targets) so the
        // interpreter (the differential oracle) can resolve them; the JIT
        // namespaces its own label blocks, but `call_function` needs the table.
        for ins in body {
            if let Instruction::Label { n } = ins {
                offsets.insert(Label(n), instrs.len());
            }
            instrs.push(ins);
        }
        func_irs.push(FunctionIr {
            name: func_atoms[i],
            arity: *arity,
            entry: entry_l,
        });
    }
    let module = DreamModule::with_defaults(image, module_atom, func_irs, instrs, offsets);
    let module = activate(module);
    let functions = func_atoms
        .into_iter()
        .map(|function| activated_atom(&module, function))
        .collect();
    (module, functions)
}

/// Like `assert_jit_matches_interp`, but asserts the function stayed
/// INTERPRETER-ONLY (the JIT correctly declined to compile it) while still
/// producing the identical result. Used for the cases the tail-call lowering
/// keeps on the deopt path (mutual/cyclic tail recursion).
fn assert_interp_only_and_matches(
    module: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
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
    assert!(
        cache.is_interpreter_only(module.module(), &func, arity),
        "function must be marked interpreter-only (the unsound case stays on deopt)"
    );
    assert_eq!(
        jit, interp,
        "even on the deopt path, JIT output must equal interpreter output"
    );
    jit
}

fn plus(bif: &BifTable) -> dreamvm_term::BifRef {
    bif.lookup("erlang", "+", 2).expect("erlang:+/2")
}
fn minus(bif: &BifTable) -> dreamvm_term::BifRef {
    bif.lookup("erlang", "-", 2).expect("erlang:-/2")
}
fn times(bif: &BifTable) -> dreamvm_term::BifRef {
    bif.lookup("erlang", "*", 2).expect("erlang:*/2")
}

/// A single body-recursive-free arithmetic op `X0 = X0 <bif> lit` (fixnum).
fn arith_x0(bif: dreamvm_term::BifRef, lit: i64) -> Instruction {
    Instruction::GcBif2 {
        fail: Label(0),
        live: 2,
        bif,
        a: Operand::Register(Register::X(0)),
        b: lit!(Term::int(lit)),
        dst: Register::X(0),
    }
}

/// `f(X) -> g(X + 1)` where `g(X) -> X * 2` is a leaf. The tail call to `g`
/// stays in compiled code (native JIT->JIT tail call over the shared frame);
/// `f` must compile (not interpreter-only) and match the interpreter.
#[test]
fn tail_call_to_leaf_stays_in_jit() {
    let atoms = AtomTable::default();
    let bif = BifTable::new();
    let (module, fns) = build_multi_module(&atoms, "tc_leaf", &[("f", 1), ("g", 1)], |entry| {
        vec![
            vec![
                arith_x0(plus(&bif), 1),
                Instruction::CallOnly {
                    label: entry(1),
                    arity: 1,
                },
            ],
            vec![arith_x0(times(&bif), 2), Instruction::Return],
        ]
    });
    // f(20) = (20 + 1) * 2 = 42.
    let r = assert_jit_matches_interp(&module, fns[0].clone(), 1, &[Term::int(20)], &bif);
    assert_eq!(r, Term::int(42), "f(20) = (20+1)*2");
    let r = assert_jit_matches_interp(&module, fns[0].clone(), 1, &[Term::int(0)], &bif);
    assert_eq!(r, Term::int(2), "f(0) = (0+1)*2");
}

/// `f(X) -> g(X + 1)`, `g(X) -> h(X * 2)`, `h(X) -> X - 3`. A tail-call CHAIN:
/// `f` tail-calls `g` which itself tail-calls `h`. `native_callable`'s recursive
/// tail-edge validation is what lets the whole acyclic chain stay in JIT.
#[test]
fn tail_call_chain_f_g_h_stays_in_jit() {
    let atoms = AtomTable::default();
    let bif = BifTable::new();
    let (module, fns) = build_multi_module(
        &atoms,
        "tc_chain",
        &[("f", 1), ("g", 1), ("h", 1)],
        |entry| {
            vec![
                vec![
                    arith_x0(plus(&bif), 1),
                    Instruction::CallOnly {
                        label: entry(1),
                        arity: 1,
                    },
                ],
                vec![
                    arith_x0(times(&bif), 2),
                    Instruction::CallOnly {
                        label: entry(2),
                        arity: 1,
                    },
                ],
                vec![arith_x0(minus(&bif), 3), Instruction::Return],
            ]
        },
    );
    // f(20) = ((20+1)*2) - 3 = 39.
    let r = assert_jit_matches_interp(&module, fns[0].clone(), 1, &[Term::int(20)], &bif);
    assert_eq!(r, Term::int(39), "f(20) = ((20+1)*2)-3");
    // g entered directly still matches (g(3) = (3*2)-3 = 3).
    let r = assert_jit_matches_interp(&module, fns[1].clone(), 1, &[Term::int(3)], &bif);
    assert_eq!(r, Term::int(3), "g(3) = (3*2)-3");
}

/// A function whose one clause RETURNS and whose other clause TAIL-CALLS a
/// sibling: `f(0) -> 0; f(X) -> g(X)` with `g(X) -> X * 10`. Verifies a native
/// tail call coexisting with a normal return in the same compiled body, on both
/// the return path and the tail-call path.
#[test]
fn tail_call_with_base_case_return_stays_in_jit() {
    let atoms = AtomTable::default();
    let bif = BifTable::new();
    let (module, fns) = build_multi_module(&atoms, "tc_branch", &[("f", 1), ("g", 1)], |entry| {
        vec![
            vec![
                // is_eq_exact X0, 0 -> if NOT equal, jump to the tail-call label.
                Instruction::IsEqExact {
                    fail: Label(100),
                    a: Operand::Register(Register::X(0)),
                    b: lit!(Term::int(0)),
                },
                // X0 == 0: return 0.
                Instruction::Move {
                    src: lit!(Term::int(0)),
                    dst: Register::X(0),
                },
                Instruction::Return,
                // X0 != 0: tail-call g(X0).
                Instruction::Label { n: 100 },
                Instruction::CallOnly {
                    label: entry(1),
                    arity: 1,
                },
            ],
            vec![arith_x0(times(&bif), 10), Instruction::Return],
        ]
    });
    // Base-case return path.
    let r = assert_jit_matches_interp(&module, fns[0].clone(), 1, &[Term::int(0)], &bif);
    assert_eq!(r, Term::int(0), "f(0) returns 0 (no tail call taken)");
    // Tail-call path.
    let r = assert_jit_matches_interp(&module, fns[0].clone(), 1, &[Term::int(7)], &bif);
    assert_eq!(r, Term::int(70), "f(7) = g(7) = 7*10");
}

/// A HEAP term (a nested tuple/list) carried as the sole argument through a
/// tail-call chain `f(T) -> g(T)`, `g(T) -> h(T)`, `h(T) -> T` must come back
/// bit-identical: the native tail calls run over the SHARED X-register frame, so
/// the heap root stays live across each call boundary (the GC-root property --
/// same slot-collected-arena model as the shipped S3d/S3a native calls). The
/// JIT path must equal the interpreter path AND equal the original term.
#[test]
fn heap_term_survives_tail_call_chain() {
    let atoms = AtomTable::default();
    let bif = BifTable::new();
    let (module, fns) = build_multi_module(
        &atoms,
        "tc_heap",
        &[("f", 1), ("g", 1), ("h", 1)],
        |entry| {
            vec![
                vec![Instruction::CallOnly {
                    label: entry(1),
                    arity: 1,
                }],
                vec![Instruction::CallOnly {
                    label: entry(2),
                    arity: 1,
                }],
                vec![Instruction::Return],
            ]
        },
    );
    let heap = Term::tuple(vec![
        Term::atom_indexed(atoms.intern("held").expect("held")),
        Term::cons(Term::int(1), Term::cons(Term::int(2), Term::nil())),
    ]);
    let r = assert_jit_matches_interp(
        &module,
        fns[0].clone(),
        1,
        std::slice::from_ref(&heap),
        &bif,
    );
    assert_eq!(
        r, heap,
        "the heap term must survive the tail-call chain intact"
    );
}

/// A SELF-tail loop combined with a general native tail call in the SAME
/// function: `f(N, Acc) -> if N == 0 -> finish(Acc); else f(N-1, Acc+1)` with
/// `finish(A) -> A * 2`. The self-`call_only` is the S3b native loop backedge;
/// the exit-clause `call_only finish` is a native tail call. Both must coexist in
/// one compiled body.
#[test]
fn self_tail_loop_with_general_tail_call_stays_in_jit() {
    let atoms = AtomTable::default();
    let bif = BifTable::new();
    let (module, fns) =
        build_multi_module(&atoms, "tc_mixed", &[("f", 2), ("finish", 1)], |entry| {
            vec![
                vec![
                    // if N (X0) != 0, jump to the loop body.
                    Instruction::IsEqExact {
                        fail: Label(100),
                        a: Operand::Register(Register::X(0)),
                        b: lit!(Term::int(0)),
                    },
                    // N == 0: X0 = Acc (X1), then tail-call finish(Acc).
                    Instruction::Move {
                        src: Operand::Register(Register::X(1)),
                        dst: Register::X(0),
                    },
                    Instruction::CallOnly {
                        label: entry(1),
                        arity: 1,
                    },
                    // Loop body: N = N-1, Acc = Acc+1, self-tail-call f.
                    Instruction::Label { n: 100 },
                    Instruction::GcBif2 {
                        fail: Label(0),
                        live: 2,
                        bif: minus(&bif),
                        a: Operand::Register(Register::X(0)),
                        b: lit!(Term::int(1)),
                        dst: Register::X(0),
                    },
                    Instruction::GcBif2 {
                        fail: Label(0),
                        live: 2,
                        bif: plus(&bif),
                        a: Operand::Register(Register::X(1)),
                        b: lit!(Term::int(1)),
                        dst: Register::X(1),
                    },
                    Instruction::CallOnly {
                        label: entry(0),
                        arity: 2,
                    },
                ],
                vec![arith_x0(times(&bif), 2), Instruction::Return],
            ]
        });
    // f(5, 0): loops to f(0, 5), then finish(5) = 10.
    let r = assert_jit_matches_interp(
        &module,
        fns[0].clone(),
        2,
        &[Term::int(5), Term::int(0)],
        &bif,
    );
    assert_eq!(r, Term::int(10), "f(5,0) loops to Acc=5 then finish(5)=10");
    let r = assert_jit_matches_interp(
        &module,
        fns[0].clone(),
        2,
        &[Term::int(0), Term::int(9)],
        &bif,
    );
    assert_eq!(
        r,
        Term::int(18),
        "f(0,9) = finish(9) = 18 (no loop iterations)"
    );
}

/// A SELF-tail loop with an `is_lt` loop-header test (so the Tier-2 unboxed
/// lattice STAYS active, unlike the `is_eq_exact` variant above which flushes
/// immediately) combined with a general native tail call in the exit clause.
/// The exit-clause `move x1 -> x0` before `call_only finish` is a lattice-
/// propagating Move: the raw value is carried in the lattice and the slab is
/// NOT written. Without flushing before the native tail call, `finish` would
/// read a STALE slab value (the original x0, not the propagated Acc). This
/// test pins the flush-before-non-self-tail-CallOnly fix.
#[test]
fn lattice_active_self_tail_loop_flushes_before_native_tail_exit() {
    let atoms = AtomTable::default();
    let bif = BifTable::new();
    let (module, fns) =
        build_multi_module(&atoms, "tc_lattice", &[("f", 2), ("finish", 1)], |entry| {
            vec![
                vec![
                    // if N (X0) >= 1, jump to the loop body. is_lt(X0, 1):
                    // N < 1 -> fall through to exit; N >= 1 -> fail -> loop body.
                    // The is_lt is in the lattice catch-all EXCLUSION set, so the
                    // lattice stays active here (unlike is_eq_exact).
                    Instruction::IsLt {
                        fail: Label(100),
                        a: Operand::Register(Register::X(0)),
                        b: lit!(Term::int(1)),
                    },
                    // N < 1 exit: X0 = Acc (X1), then tail-call finish(Acc).
                    // The Move propagates X1's raw lattice value to X0 WITHOUT
                    // writing the slab. The native tail call must flush first
                    // or finish reads a stale X0.
                    Instruction::Move {
                        src: Operand::Register(Register::X(1)),
                        dst: Register::X(0),
                    },
                    Instruction::CallOnly {
                        label: entry(1),
                        arity: 1,
                    },
                    // Loop body: N = N-1, Acc = Acc+1, self-tail-call f.
                    Instruction::Label { n: 100 },
                    Instruction::GcBif2 {
                        fail: Label(0),
                        live: 2,
                        bif: minus(&bif),
                        a: Operand::Register(Register::X(0)),
                        b: lit!(Term::int(1)),
                        dst: Register::X(0),
                    },
                    Instruction::GcBif2 {
                        fail: Label(0),
                        live: 2,
                        bif: plus(&bif),
                        a: Operand::Register(Register::X(1)),
                        b: lit!(Term::int(1)),
                        dst: Register::X(1),
                    },
                    Instruction::CallOnly {
                        label: entry(0),
                        arity: 2,
                    },
                ],
                vec![arith_x0(times(&bif), 2), Instruction::Return],
            ]
        });
    // f(0, 9): N < 1 immediately -> exit -> finish(9) = 18.
    // Without the flush-before-native-tail-call fix, finish would read the
    // stale x0 (the original N=0) and return 0, not 18.
    let r = assert_jit_matches_interp(
        &module,
        fns[0].clone(),
        2,
        &[Term::int(0), Term::int(9)],
        &bif,
    );
    assert_eq!(
        r,
        Term::int(18),
        "f(0,9): the lattice-propagated Acc must reach finish (stale-slab-read fix)"
    );
    // f(5, 0): loops to f(0, 5), then finish(5) = 10.
    let r = assert_jit_matches_interp(
        &module,
        fns[0].clone(),
        2,
        &[Term::int(5), Term::int(0)],
        &bif,
    );
    assert_eq!(r, Term::int(10), "f(5,0) loops to Acc=5 then finish(5)=10");
}

/// A SELF-tail loop with a small integer `select_val` loop-header test. The
/// selector sends `N == 0` to the exit clause and all other integer values to
/// the recursive case. The header must stay lattice-transparent, otherwise the
/// raw accumulator is flushed and reloaded every iteration.
#[cfg(feature = "unsafe-jit")]
#[test]
fn lattice_active_self_tail_loop_with_small_int_select_header() {
    let atoms = AtomTable::default();
    let bif = BifTable::new();
    let (module, fns) = build_multi_module(
        &atoms,
        "tc_select_lattice",
        &[("f", 2), ("finish", 1)],
        |entry| {
            vec![
                vec![
                    // N == 0 -> exit; any other integer value -> loop body.
                    Instruction::SelectVal {
                        src: Operand::Register(Register::X(0)),
                        fail: Label(100),
                        cases: vec![(dreamvm_ir::ModuleValue::Small(0), Label(101))],
                    },
                    // Exit: X0 = Acc (X1), then tail-call finish(Acc). The Move
                    // propagates the lattice raw value; the tail call must flush.
                    Instruction::Label { n: 101 },
                    Instruction::Move {
                        src: Operand::Register(Register::X(1)),
                        dst: Register::X(0),
                    },
                    Instruction::CallOnly {
                        label: entry(1),
                        arity: 1,
                    },
                    // Loop body: N = N-1, Acc = Acc+1, self-tail-call f.
                    Instruction::Label { n: 100 },
                    Instruction::GcBif2 {
                        fail: Label(0),
                        live: 2,
                        bif: minus(&bif),
                        a: Operand::Register(Register::X(0)),
                        b: lit!(Term::int(1)),
                        dst: Register::X(0),
                    },
                    Instruction::GcBif2 {
                        fail: Label(0),
                        live: 2,
                        bif: plus(&bif),
                        a: Operand::Register(Register::X(1)),
                        b: lit!(Term::int(1)),
                        dst: Register::X(1),
                    },
                    Instruction::CallOnly {
                        label: entry(0),
                        arity: 2,
                    },
                ],
                vec![arith_x0(times(&bif), 2), Instruction::Return],
            ]
        },
    );

    let before = lattice_activations();
    let r = assert_jit_matches_interp(
        &module,
        fns[0].clone(),
        2,
        &[Term::int(0), Term::int(9)],
        &bif,
    );
    assert_eq!(r, Term::int(18), "f(0,9) exits through finish");
    let after = lattice_activations();
    assert!(
        after > before,
        "small-int select_val loop header must activate the lattice ({} -> {})",
        before,
        after
    );

    let r = assert_jit_matches_interp(
        &module,
        fns[0].clone(),
        2,
        &[Term::int(5), Term::int(0)],
        &bif,
    );
    assert_eq!(r, Term::int(10), "f(5,0) loops to Acc=5 then finish(5)");
}

/// A SELF-tail accumulator loop whose base-case exit writes a non-fixnum into
/// an accumulator before returning: `f(N, Acc) -> done` when `N < 1`, otherwise
/// `f(N - 1, Acc + 1)`. The exit write cannot reach the self-tail backedge, so
/// the recursive case is still lattice-shaped and should establish the PHI.
#[test]
fn lattice_allows_nonfixnum_accumulator_write_on_base_case_exit() {
    let atoms = AtomTable::default();
    let bif = BifTable::new();
    let done: erly_symbols::Atom = "done".parse().expect("done atom");
    let (module, fns) = build_multi_module_with_atoms(
        &atoms,
        "tc_lattice_exit",
        &[("f", 2)],
        &["done"],
        |image, _entry| {
            let done = image.locus_of(&done).expect("done locus");
            vec![vec![
                // if N (X0) >= 1, jump to the loop body. is_lt(X0, 1):
                // N < 1 -> fall through to exit; N >= 1 -> fail -> loop body.
                Instruction::IsLt {
                    fail: Label(100),
                    a: Operand::Register(Register::X(0)),
                    b: lit!(Term::int(1)),
                },
                // Base-case exit: write a non-fixnum to an accumulator and return.
                // This path cannot reach the self-tail backedge.
                Instruction::Move {
                    src: Operand::Literal(Box::new(ModuleValue::Atom(done))),
                    dst: Register::X(0),
                },
                Instruction::Return,
                // Recursive case: N = N-1, Acc = Acc+1, self-tail-call f.
                Instruction::Label { n: 100 },
                Instruction::GcBif2 {
                    fail: Label(0),
                    live: 2,
                    bif: minus(&bif),
                    a: Operand::Register(Register::X(0)),
                    b: lit!(Term::int(1)),
                    dst: Register::X(0),
                },
                Instruction::GcBif2 {
                    fail: Label(0),
                    live: 2,
                    bif: plus(&bif),
                    a: Operand::Register(Register::X(1)),
                    b: lit!(Term::int(1)),
                    dst: Register::X(1),
                },
                Instruction::CallOnly {
                    label: Label(2),
                    arity: 2,
                },
            ]]
        },
    );

    let r = assert_jit_matches_interp(
        &module,
        fns[0].clone(),
        2,
        &[Term::int(5), Term::int(0)],
        &bif,
    );
    assert_eq!(
        r,
        Term::atom_indexed(activated_named_atom(&module, "done")),
        "f(5,0) must exit with done"
    );
}

/// Terminating MUTUAL tail recursion `p(N,Acc) -> q(N-1,Acc+1)` /
/// `q(N,Acc) -> p(N-1,Acc+1)` (base case `_(0,Acc) -> Acc`). This is the
/// canonical 2-function tail-call CYCLE: `p` tail-calls `q`, `q` tail-calls
/// `p`. It now COMPILES in recursion mode (the tail-cycle increment) as a
/// batch-compiled SCC whose inter-member edges are `CallOnly`: each member tail
/// call lowers to a budget-checked native tail call that unwinds to the
/// interpreter when the reduction burst is spent. The native machine-stack
/// depth is bounded by the burst clamp (each native tail call charges >= 1).
/// `p` must compile (not interpreter-only) and match the interpreter.
#[test]
fn mutual_tail_recursion_compiles_and_matches_interpreter() {
    let atoms = AtomTable::default();
    let bif = BifTable::new();
    let body = |other: &dyn Fn() -> Label| {
        vec![
            // if N (X0) != 0, jump to the recursive clause.
            Instruction::IsEqExact {
                fail: Label(100),
                a: Operand::Register(Register::X(0)),
                b: lit!(Term::int(0)),
            },
            // N == 0: return Acc (X1).
            Instruction::Move {
                src: Operand::Register(Register::X(1)),
                dst: Register::X(0),
            },
            Instruction::Return,
            // else: N = N-1, Acc = Acc+1, tail-call the OTHER member.
            Instruction::Label { n: 100 },
            Instruction::GcBif2 {
                fail: Label(0),
                live: 2,
                bif: minus(&bif),
                a: Operand::Register(Register::X(0)),
                b: lit!(Term::int(1)),
                dst: Register::X(0),
            },
            Instruction::GcBif2 {
                fail: Label(0),
                live: 2,
                bif: plus(&bif),
                a: Operand::Register(Register::X(1)),
                b: lit!(Term::int(1)),
                dst: Register::X(1),
            },
            Instruction::CallOnly {
                label: other(),
                arity: 2,
            },
        ]
    };
    let (module, fns) = build_multi_module(&atoms, "tc_mutual", &[("p", 2), ("q", 2)], |entry| {
        vec![body(&|| entry(1)), body(&|| entry(0))]
    });
    // p(6, 0): 6 alternating steps, each +1 -> Acc = 6.
    let r = assert_jit_matches_interp(
        &module,
        fns[0].clone(),
        2,
        &[Term::int(6), Term::int(0)],
        &bif,
    );
    assert_eq!(r, Term::int(6), "p(6,0) = 6 (mutual tail cycle)");
    // A deeper run exercises the burst clamp + the unwind/reconstruct cadence.
    let r = assert_jit_matches_interp(
        &module,
        fns[0].clone(),
        2,
        &[Term::int(50_000), Term::int(0)],
        &bif,
    );
    assert_eq!(
        r,
        Term::int(50_000),
        "p(50000,0) = 50000 (deep mutual tail cycle, many burst unwinds)"
    );
    // Entering via the OTHER member must also match (every member is a valid
    // entry point: each gets its own cache entry).
    let r = assert_jit_matches_interp(
        &module,
        fns[1].clone(),
        2,
        &[Term::int(7), Term::int(0)],
        &bif,
    );
    assert_eq!(r, Term::int(7), "q(7,0) = 7 (cycle entered via q)");
}

/// A 3-function tail-call CYCLE: `a` tail-calls `b`, `b` tail-calls `c`, `c`
/// tail-calls `a` (base case `_(0,Acc) -> Acc`). Generalises the 2-function
/// mutual case and proves the SCC admission + batch compile handle a cycle
/// longer than a pair. Must compile (not interpreter-only) and match.
#[test]
fn three_function_tail_cycle_compiles_and_matches_interpreter() {
    let atoms = AtomTable::default();
    let bif = BifTable::new();
    let body = |next: &dyn Fn() -> Label| {
        vec![
            Instruction::IsEqExact {
                fail: Label(100),
                a: Operand::Register(Register::X(0)),
                b: lit!(Term::int(0)),
            },
            Instruction::Move {
                src: Operand::Register(Register::X(1)),
                dst: Register::X(0),
            },
            Instruction::Return,
            Instruction::Label { n: 100 },
            Instruction::GcBif2 {
                fail: Label(0),
                live: 2,
                bif: minus(&bif),
                a: Operand::Register(Register::X(0)),
                b: lit!(Term::int(1)),
                dst: Register::X(0),
            },
            Instruction::GcBif2 {
                fail: Label(0),
                live: 2,
                bif: plus(&bif),
                a: Operand::Register(Register::X(1)),
                b: lit!(Term::int(1)),
                dst: Register::X(1),
            },
            Instruction::CallOnly {
                label: next(),
                arity: 2,
            },
        ]
    };
    let (module, fns) = build_multi_module(
        &atoms,
        "tc_cycle3",
        &[("a", 2), ("b", 2), ("c", 2)],
        |entry| vec![body(&|| entry(1)), body(&|| entry(2)), body(&|| entry(0))],
    );
    // a(9, 0): 9 steps around the 3-cycle, each +1 -> Acc = 9.
    let r = assert_jit_matches_interp(
        &module,
        fns[0].clone(),
        2,
        &[Term::int(9), Term::int(0)],
        &bif,
    );
    assert_eq!(r, Term::int(9), "a(9,0) = 9 (3-function tail cycle)");
    let r = assert_jit_matches_interp(
        &module,
        fns[0].clone(),
        2,
        &[Term::int(30_000), Term::int(0)],
        &bif,
    );
    assert_eq!(
        r,
        Term::int(30_000),
        "a(30000,0) deep 3-cycle, many burst unwinds"
    );
}

/// A HEAP term (a nested tuple/list) carried as the sole argument through a
/// mutual tail-call cycle `p(T) -> q(T)`, `q(T) -> p(T)` (base case via a
/// step counter in X0) must come back bit-identical: the native tail calls run
/// over the SHARED X-register frame, so the heap root stays live across each
/// native call boundary AND each mid-cycle burst-unwind (the term lives in the
/// process X bank, which is the GC root, and the tail-call unwind spills no Y
/// frame). Pins the GC-safety property for the tail-cycle path.
#[test]
fn heap_term_survives_tail_cycle() {
    let atoms = AtomTable::default();
    let bif = BifTable::new();
    // p(N, T) / q(N, T): shuttle T back and forth N times, return T at 0.
    let body = |other: &dyn Fn() -> Label| {
        vec![
            Instruction::IsEqExact {
                fail: Label(100),
                a: Operand::Register(Register::X(0)),
                b: lit!(Term::int(0)),
            },
            // N == 0: return T (X1).
            Instruction::Move {
                src: Operand::Register(Register::X(1)),
                dst: Register::X(0),
            },
            Instruction::Return,
            // else: N = N-1, tail-call other(N-1, T).
            Instruction::Label { n: 100 },
            Instruction::GcBif2 {
                fail: Label(0),
                live: 2,
                bif: minus(&bif),
                a: Operand::Register(Register::X(0)),
                b: lit!(Term::int(1)),
                dst: Register::X(0),
            },
            Instruction::CallOnly {
                label: other(),
                arity: 2,
            },
        ]
    };
    let (module, fns) = build_multi_module(&atoms, "tc_heap", &[("p", 2), ("q", 2)], |entry| {
        vec![body(&|| entry(1)), body(&|| entry(0))]
    });
    let heap = Term::tuple(vec![
        Term::atom_indexed(atoms.intern("held").expect("held")),
        Term::cons(Term::int(1), Term::cons(Term::int(2), Term::nil())),
    ]);
    // A deep run forces many burst unwinds while the heap term is live in X1.
    let r = assert_jit_matches_interp(
        &module,
        fns[0].clone(),
        2,
        &[Term::int(20_000), heap.clone()],
        &bif,
    );
    assert_eq!(
        r, heap,
        "the heap term must survive the tail cycle (incl. burst unwinds) intact"
    );
}

/// A tail-call cycle that reaches an UNSUPPORTED op stays on the deopt path
/// (interpreter-only), yet still matches the interpreter. This is the successor
/// to the old "mutual tail recursion stays on deopt" pin: now that a clean
/// mutual tail cycle COMPILES, the negative pin moves to the shape the JIT
/// still cannot lower -- a cycle member whose body makes a cross-module
/// `call_ext` (recursion mode + cross-module call cannot coexist). The whole
/// SCC rejects, both members stay interpreter-only, and the result matches.
#[test]
fn tail_cycle_reaching_an_unsupported_op_stays_on_deopt_but_matches() {
    let atoms = AtomTable::default();
    let bif = BifTable::new();
    // p(N,Acc) -> q(N-1, Acc+1); q(N,Acc) -> p(N-1, Acc+1), BUT q ALSO makes a
    // cross-module call_ext (unsupported in recursion mode). The cross-module
    // call rejects the whole SCC.
    let p_body = |q_entry: &dyn Fn() -> Label| {
        vec![
            Instruction::IsEqExact {
                fail: Label(100),
                a: Operand::Register(Register::X(0)),
                b: lit!(Term::int(0)),
            },
            Instruction::Move {
                src: Operand::Register(Register::X(1)),
                dst: Register::X(0),
            },
            Instruction::Return,
            Instruction::Label { n: 100 },
            Instruction::GcBif2 {
                fail: Label(0),
                live: 2,
                bif: minus(&bif),
                a: Operand::Register(Register::X(0)),
                b: lit!(Term::int(1)),
                dst: Register::X(0),
            },
            Instruction::GcBif2 {
                fail: Label(0),
                live: 2,
                bif: plus(&bif),
                a: Operand::Register(Register::X(1)),
                b: lit!(Term::int(1)),
                dst: Register::X(1),
            },
            Instruction::CallOnly {
                label: q_entry(),
                arity: 2,
            },
        ]
    };
    let (module, fns) = build_multi_module_with_atoms(
        &atoms,
        "tc_unsupp",
        &[("p", 2), ("q", 2)],
        &["no_such_module", "no_such_fn"],
        |image, entry| {
            // q's body: the recursive tail call back to p, PLUS a cross-module
            // call_ext that makes the SCC non-admissible (recursion mode rejects
            // CallExt outright). The call_ext targets a foreign module/func that
            // need not exist because admission rejects before any resolution.
            let foreign = dreamvm_ir::ExtFunc {
                module: image
                    .locus_of(&"no_such_module".parse().expect("foreign module"))
                    .expect("foreign module locus"),
                function: image
                    .locus_of(&"no_such_fn".parse().expect("foreign function"))
                    .expect("foreign function locus"),
                arity: 0,
                bif_slot: None,
            };
            vec![
                p_body(&|| entry(1)),
                vec![
                    Instruction::IsEqExact {
                        fail: Label(100),
                        a: Operand::Register(Register::X(0)),
                        b: lit!(Term::int(0)),
                    },
                    Instruction::Move {
                        src: Operand::Register(Register::X(1)),
                        dst: Register::X(0),
                    },
                    Instruction::Return,
                    Instruction::Label { n: 100 },
                    Instruction::GcBif2 {
                        fail: Label(0),
                        live: 2,
                        bif: minus(&bif),
                        a: Operand::Register(Register::X(0)),
                        b: lit!(Term::int(1)),
                        dst: Register::X(0),
                    },
                    Instruction::GcBif2 {
                        fail: Label(0),
                        live: 2,
                        bif: plus(&bif),
                        a: Operand::Register(Register::X(1)),
                        b: lit!(Term::int(1)),
                        dst: Register::X(1),
                    },
                    Instruction::CallExt {
                        arity: 0,
                        dest: foreign,
                    },
                    Instruction::CallOnly {
                        label: entry(0),
                        arity: 2,
                    },
                ],
            ]
        },
    );
    // p stays interpreter-only (the SCC rejects because q has a CallExt). The
    // run still matches the interpreter (q's call_ext would raise at runtime in
    // BOTH engines, so use a base-case input that returns before reaching q's
    // call_ext -- pinning the ADMISSION rejection, not a runtime raise).
    let r = assert_interp_only_and_matches(
        &module,
        fns[0].clone(),
        2,
        &[Term::int(0), Term::int(42)],
        &bif,
    );
    assert_eq!(
        r,
        Term::int(42),
        "p(0,42) = 42 (base case; the SCC is interpreter-only by admission)"
    );
}

// ---------------------------------------------------------------------------
// Mid-run preemption: a long-running JIT'd self-tail loop YIELDS at the
// reduction budget and RESUMES to the interpreter's result (#155)
// ---------------------------------------------------------------------------

/// The self-tail-loop suspension point (S3b), proven byte-equivalent to the
/// interpreter INCLUDING yielding + resuming. A JIT'd function that runs long --
/// here `gc_stress:run/2`, a self-tail accumulator loop of many thousand
/// iterations -- must not monopolise a scheduler slot: at the loop backedge it
/// checks the reduction budget and, when spent, returns `LeafJitOutcome::Yielded`
/// with the loop state live in the process X bank (Y-stack empty at the backedge
/// -- the S3b GC-safety invariant), exactly mirroring the interpreter's
/// `InterpError::Yielded` at a reduction boundary.
///
/// The SAME loop is driven two ways over the SAME small per-slot reduction budget:
///   * through a real preemptible interpreter `Dispatcher` slot loop (the oracle),
///     resetting the budget and re-dispatching on every yield; and
///   * through `execute_jit` directly, resetting the budget and re-entering the
///     native loop on every `Yielded` (what the live seam does across slots).
///
/// The load-bearing assertions:
///   1. Both YIELD many times under the small budget -- neither runs the whole
///      loop in one slot. Without the S3b backedge reduction-yield the JIT would
///      return `Ran` on the first slot (the starvation regression) and `jit_slots`
///      would be 1, failing this.
///   2. The JIT resumes across all those slots to the EXACT interpreter result
///      (and to the single-shot `call_function` result) -- resume correctness.
///   3. The two engines consume the SAME total reductions to within the
///      yield-boundary granularity (one reduction per slot: the interpreter yields
///      at per-instruction granularity and re-charges the boundary instruction on
///      resume, whereas the JIT yields at iteration granularity at the backedge).
///      This is the "yields at the same reduction budget" property -- the JIT is
///      preempted on the same reduction schedule as the interpreter.
#[cfg(feature = "unsafe-jit")]
#[test]
fn self_tail_loop_yields_at_budget_and_resumes_equivalent_to_interp() {
    use dreamvm_ir::lower;
    use dreamvm_jit_cranelift::execute_jit;
    use dreamvm_loader::parse_beam;

    /// `execute_jit` requires the full 1024-slot X bank (fixed codegen offsets).
    const X_REG_SLAB: usize = 1024;

    /// Drive `func(args)` through a real preemptible interpreter `Dispatcher`,
    /// resetting `slot_budget` and re-dispatching on every reduction-yield.
    /// Returns `(result, slots, total_reductions_consumed)`. No JIT hook is
    /// registered, so this is the PURE interpreter oracle.
    fn drive_interp(
        module: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
        func: &dreamvm_term::AtomIndex,
        args: &[Term],
        bif: &BifTable,
        slot_budget: i32,
    ) -> (Term, usize, i64) {
        let node = "nonode@nohost"
            .parse::<erly_symbols::Atom>()
            .expect("node atom");
        let pid = dreamvm_term::Pid::external(erly_symbols::Pid::new(node, 0, 0, 0));
        let mut process = dreamvm_interp::Process::new(pid);
        process.seed_activated_dispatch_module(Arc::clone(module));
        process.set_args(args);
        process.ip = module
            .module()
            .resolve_function(func.atom(), args.len() as u32)
            .expect("resolve entry");
        let mut slots = 0usize;
        let mut total_reds: i64 = 0;
        loop {
            process.fcalls = slot_budget;
            let step = dreamvm_interp::Dispatcher::new(&mut process, module, bif, None)
                .with_preemptible(true)
                .run();
            slots += 1;
            total_reds += (slot_budget - process.fcalls) as i64;
            assert!(slots < 5_000_000, "interp: runaway (no progress)");
            match step {
                Ok(t) => return (t, slots, total_reds),
                Err(dreamvm_interp::InterpError::Yielded { .. }) => continue,
                Err(e) => panic!("interp slot error: {e:?}"),
            }
        }
    }

    /// Drive the compiled `func` through `execute_jit`, resetting `slot_budget`
    /// and re-entering the native loop on every `Yielded` (loop state lives in the
    /// caller-owned X bank, so re-entry resumes it). Returns
    /// `(result, slots, total_reductions_consumed)`.
    fn drive_jit(
        module: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
        func: &dreamvm_term::AtomIndex,
        arity: u32,
        args: &[Term],
        bif: &BifTable,
        slot_budget: i32,
    ) -> (Term, usize, i64) {
        let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("create JitCompiler");
        let compiled = compiler
            .compile_function(module, func.clone(), arity)
            .expect("self-tail loop must JIT-compile as an S3b native loop");
        let mut x_regs = vec![Term::nil(); X_REG_SLAB];
        for (i, a) in args.iter().enumerate() {
            x_regs[i] = a.clone();
        }
        let mut slots = 0usize;
        let mut total_reds: i64 = 0;
        loop {
            let mut fcalls = slot_budget;
            let outcome = execute_jit(
                compiled.code_ptr,
                func.clone(),
                arity,
                module,
                &mut x_regs,
                bif,
                &mut fcalls,
                false,
                // native_yield_allowed = true: this test models a PREEMPTIBLE
                // scheduler context (its interp oracle runs
                // `with_preemptible(true)`), so the JIT self-tail loop must be
                // permitted to yield at the backedge budget -- the property the
                // test asserts. Before self-tail backedges honoured this flag the
                // arg was dead (the loop yielded unconditionally); now that the
                // flag is load-bearing, the preemptible oracle requires `true`,
                // matching `run_or_interpret` and the s3b sibling test.
                true,
                None,
                None,
            );
            slots += 1;
            total_reds += (slot_budget - fcalls) as i64;
            assert!(slots < 5_000_000, "jit: runaway (no progress)");
            match outcome {
                dreamvm_interp::LeafJitOutcome::Ran(r) => {
                    return (r.expect("loop result"), slots, total_reds);
                }
                dreamvm_interp::LeafJitOutcome::Yielded => continue,
                dreamvm_interp::LeafJitOutcome::Unwound { .. } => {
                    panic!("a self-tail loop must YIELD, not unwind (non-tail path)")
                }
                dreamvm_interp::LeafJitOutcome::NotCompiled
                | dreamvm_interp::LeafJitOutcome::InterpreterOnly => {
                    panic!("a compiled self-tail loop must run natively")
                }
                dreamvm_interp::LeafJitOutcome::NativeRecursionYield { .. } => {
                    panic!("native recursion yield is disabled for this standalone run")
                }
                dreamvm_interp::LeafJitOutcome::ProcessExit { .. } => {
                    panic!("a standalone self-tail loop must never take a process exit")
                }
            }
        }
    }

    let bif = BifTable::new();
    let repr =
        parse_beam(dreamvm_test_fixtures::fixture_bytes("gc_stress")).expect("parse gc_stress");
    let module = activate(lower(&repr, &bif).expect("lower gc_stress"));
    let run = support::activated_function(&module, "run", 2);

    // A many-thousand-iteration loop with a small per-slot budget: the loop cost
    // (~6 reductions/iteration) far exceeds the budget, so BOTH engines yield
    // dozens of times before completing. The exact anchor value is verified
    // against OTP (gc_stress:run/2 doc): sum(i=1..N: 3*i + 3).
    let n: i64 = 5_000;
    let args = [Term::int(n), Term::int(0)];
    let slot_budget: i32 = 500;

    // OTP anchor (closed form): gc_stress:run/2 is `sum(i=1..N: 3*i + 3)`, the
    // value the crate's differential oracle verified against OTP. An independent
    // cross-check on the interpreter oracle below. (A single-shot `call_function`
    // reference is deliberately NOT used: this equivalence binary registers the
    // process-global JIT factory in another test, so a single-shot call on a
    // self-tail loop can route through the JIT and yield with no scheduler to
    // resume it -- the preemptible `Dispatcher` IS the interpreter oracle here.)
    let anchor = Term::int(3 * (n * (n + 1) / 2) + 3 * n);

    // The preemptible interpreter `Dispatcher` slot loop is the oracle (the same
    // oracle the #207 reduction differentials use).
    let (interp_val, interp_slots, interp_reds) =
        drive_interp(&module, &run, &args, &bif, slot_budget);
    let (jit_val, jit_slots, jit_reds) = drive_jit(&module, &run, 2, &args, &bif, slot_budget);

    // (1) Resume correctness: both drivers reproduce the loop's value across every
    //     yield/resume slot boundary, and agree with each other and the OTP anchor.
    assert_eq!(
        interp_val, anchor,
        "the preemptible interpreter must resume across yields to the OTP anchor"
    );
    assert_eq!(
        jit_val, interp_val,
        "the JIT must resume across yields to the interpreter result (JIT == interp)"
    );

    // (2) Preemption (the load-bearing property): a long-running loop must NOT
    //     monopolise a slot -- both engines yield many times under the small
    //     budget. If the S3b backedge yield were absent the JIT would return `Ran`
    //     in one slot (jit_slots == 1) and this would fail.
    assert!(
        interp_slots > 5,
        "the interpreter must yield across many slots (got {interp_slots})"
    );
    assert!(
        jit_slots > 5,
        "the JIT self-tail loop must yield across many slots, not monopolise one \
         (got {jit_slots} slots) -- the mid-run-preemption property"
    );

    // (3) Same reduction schedule: the two engines consume identical total
    //     reductions to within the yield-boundary granularity (one reduction per
    //     slot -- the interpreter yields at per-instruction granularity and
    //     re-charges the boundary instruction on resume; the JIT yields at the
    //     backedge at iteration granularity). Equal-within-granularity is the
    //     "JIT yields at the same reduction budget as the interpreter" property.
    let red_diff = (jit_reds - interp_reds).abs();
    assert!(
        red_diff <= interp_slots.max(jit_slots) as i64,
        "JIT reductions ({jit_reds}) must equal interpreter reductions \
         ({interp_reds}) to within the yield-boundary granularity \
         (diff {red_diff}, interp_slots {interp_slots}, jit_slots {jit_slots})"
    );
}

// ---------------------------------------------------------------------------
// Cross-module CallExt / CallExtOnly native lowering (P1/P2)
// ---------------------------------------------------------------------------
//
// The constructed-IR `call_function` harness has no `module_table`, so it CANNOT
// drive a cross-module `CallExt` through the interpreter directly (the callee
// module would not resolve). The cross-module native lowering's end-to-end
// correctness is therefore pinned by `crates/dreamvm/tests/jit_callext_reload.rs`
// (a real `.beam` hot-swap oracle). These tests pin the lowering's VALUE
// correctness at the codegen level: the JIT cross-module caller is compiled with
// an `ExtView` (the callee already compiled + `ext_callable`), run via
// `execute_jit`, and its result is diffed against the INTERPRETER running an
// EQUIVALENT same-module program (the callee's body reached by a local `Call`).
// That is a genuine interp-vs-JIT differential: both programs are semantically
// identical, one exercises the native cross-module call, the other the
// interpreter's local call. A mis-lowered CallExt continuation, a wrong baked
// `FuncId`, or a broken shared-frame arg marshal surfaces as an inequality.

#[cfg(feature = "unsafe-jit")]
mod callext_native {
    use super::support::{activate, activated_atom};
    use super::{AtomTable, BifTable, Label, Operand, Register, Term, offsets_by_scan};
    use dreamvm_ir::{DreamModule, ExtFunc, FunctionIr, Instruction};
    use dreamvm_jit_cranelift::{DispatchTable, ExtTargetView, ExtView, JitCompiler, execute_jit};
    use dreamvm_term::BifRef;
    use std::sync::Arc;

    /// The full 1024-slot X bank the codegen's fixed offsets require.
    const X_REG_SLAB: usize = 1024;

    /// Build a single-function leaf module `mname` exporting `fname/arity` whose
    /// body (after the standard `FuncInfo` preamble) is `body`.
    fn leaf_module<const N: usize>(
        _table: &AtomTable,
        mname: &str,
        fname: &str,
        arity: u32,
        extra_atoms: [&str; N],
        body: impl FnOnce(
            &dreamvm_ir::PortableModuleAtomImage,
            &[dreamvm_ir::ModuleAtomIndex; N],
        ) -> Vec<Instruction>,
    ) -> (
        Arc<dreamvm_code_server::ActivatedExecutionModule>,
        dreamvm_term::AtomIndex,
        dreamvm_term::AtomIndex,
    ) {
        let module_identity: erly_symbols::Atom = mname.parse().expect("valid module atom");
        let function_identity: erly_symbols::Atom = fname.parse().expect("valid function atom");
        let extra_identities = extra_atoms.map(|name| {
            name.parse::<erly_symbols::Atom>()
                .expect("valid extra atom")
        });
        let image = dreamvm_ir::PortableModuleAtomImage::deduplicated(
            [module_identity.clone(), function_identity.clone()]
                .into_iter()
                .chain(extra_identities.iter().cloned()),
        )
        .expect("leaf portable atom image");
        let m = image.locus_of(&module_identity).expect("module locus");
        let f = image.locus_of(&function_identity).expect("function locus");
        let extra_loci = extra_identities.map(|atom| {
            image
                .locus_of(&atom)
                .expect("extra atom belongs to leaf image")
        });
        let mut instrs = vec![
            Instruction::Label { n: 1 },
            Instruction::FuncInfo {
                module: m,
                function: f,
                arity,
            },
            Instruction::Label { n: 2 },
        ];
        instrs.extend(body(&image, &extra_loci));
        let mut offsets = offsets_by_scan(&instrs);
        // FuncInfo body label (2) is always at index 2 here; offsets_by_scan
        // already recorded every Label, so just assert presence.
        assert!(offsets.contains_key(&Label(2)));
        let _ = &mut offsets;
        let module = DreamModule::with_defaults(
            image,
            m,
            vec![FunctionIr {
                name: f,
                arity,
                entry: Label(2),
            }],
            instrs,
            offsets,
        );
        let module = activate(module);
        let m = activated_atom(&module, m);
        let f = activated_atom(&module, f);
        (module, m, f)
    }

    fn plus(bif: &BifTable) -> BifRef {
        bif.lookup("erlang", "+", 2).expect("erlang:+/2")
    }

    fn times(bif: &BifTable) -> BifRef {
        bif.lookup("erlang", "*", 2).expect("erlang:*/2")
    }

    /// Run `func/arity(args)` through the interpreter (`call_function`) as the
    /// differential oracle. The function must be reachable in a single module.
    fn interp_oracle(
        module: &Arc<dreamvm_code_server::ActivatedExecutionModule>,
        func: &dreamvm_term::AtomIndex,
        args: &[Term],
        bif: &BifTable,
    ) -> Term {
        dreamvm_interp::call_function(module, func.clone(), args, bif)
            .expect("interpreter oracle must produce a result")
    }

    /// A NON-TAIL cross-module `CallExt` whose result feeds a local continuation:
    /// the caller `a:hot(X) = b:inc(X) + 1000`. The native lowering must resume at
    /// the post-CallExt continuation block with the callee's result in X0, then run
    /// the local `+ 1000`. The oracle is the same-module equivalent
    /// `o:hot(X) = o:local_inc(X) + 1000` run through the interpreter.
    #[test]
    fn callext_native_non_tail_call_matches_interp() {
        let table = AtomTable::default();
        let bif = Arc::new(BifTable::new());
        let mut compiler = JitCompiler::new(Arc::clone(&bif)).expect("create JitCompiler");
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());

        // The leaf callee: b:inc(X) -> X + 1.
        let (bmod, b_name, inc) = leaf_module(&table, "cxn_b", "inc", 1, [], |_, []| {
            vec![
                Instruction::GcBif2 {
                    fail: Label(0),
                    live: 2,
                    bif: plus(&bif),
                    a: Operand::Register(Register::X(0)),
                    b: lit!(Term::int(1)),
                    dst: Register::X(0),
                },
                Instruction::Return,
            ]
        });

        // Compile the callee FIRST so its FuncId is a stable native target, and
        // verify it classifies as ext_callable (a module-agnostic leaf).
        let b_compiled = compiler
            .compile_function(&bmod, inc.clone(), 1)
            .expect("compile callee b:inc/1");
        assert!(b_compiled.ext_callable, "b:inc/1 must be ext_callable");

        let mut ext_view = ExtView::new();
        let mut dispatch = DispatchTable::default();
        ext_view.insert(
            (b_name.atom().clone(), inc.atom().clone(), 1),
            ExtTargetView::new(true).with_code_ptr(b_compiled.code_ptr),
        );

        // The cross-module caller: a:hot(X) -> b:inc(X) + 1000.
        let (amod, _a_name, hot) = leaf_module(
            &table,
            "cxn_a",
            "hot",
            1,
            ["cxn_b", "inc"],
            |_, [callee_module, callee_function]| {
                vec![
                    Instruction::CallExt {
                        arity: 1,
                        dest: ExtFunc {
                            module: *callee_module,
                            function: *callee_function,
                            arity: 1,
                            bif_slot: None,
                        },
                    },
                    Instruction::GcBif2 {
                        fail: Label(0),
                        live: 2,
                        bif: plus(&bif),
                        a: Operand::Register(Register::X(0)),
                        b: lit!(Term::int(1000)),
                        dst: Register::X(0),
                    },
                    Instruction::Return,
                ]
            },
        );
        let a_compiled = compiler
            .compile_function_with_ext(&amod, hot.clone(), 1, &ext_view, &epoch, &mut dispatch)
            .expect("compile caller a:hot/1 with the ext view");
        assert!(
            a_compiled.has_ext_calls,
            "a:hot/1 must have native-lowered its CallExt (has_ext_calls) -- \
             otherwise this is not exercising the cross-module native path"
        );

        // The interpreter oracle: o:hot(X) -> local_inc(X) + 1000, same-module.
        let (omod, _o_name, o_hot) = leaf_module(
            &table,
            "cxn_o",
            "hot",
            1,
            ["local_inc"],
            |image, [local_inc]| {
                vec![
                    Instruction::Call {
                        arity: 1,
                        label: Label(4),
                    },
                    Instruction::GcBif2 {
                        fail: Label(0),
                        live: 2,
                        bif: plus(&bif),
                        a: Operand::Register(Register::X(0)),
                        b: lit!(Term::int(1000)),
                        dst: Register::X(0),
                    },
                    Instruction::Return,
                    // local_inc/1: X0 = X0 + 1.
                    Instruction::Label { n: 3 },
                    Instruction::FuncInfo {
                        module: image
                            .locus_of(&"cxn_o".parse().expect("oracle module"))
                            .expect("oracle module locus"),
                        function: *local_inc,
                        arity: 1,
                    },
                    Instruction::Label { n: 4 },
                    Instruction::GcBif2 {
                        fail: Label(0),
                        live: 2,
                        bif: plus(&bif),
                        a: Operand::Register(Register::X(0)),
                        b: lit!(Term::int(1)),
                        dst: Register::X(0),
                    },
                    Instruction::Return,
                ]
            },
        );

        for &arg in &[41_i64, 0, -5, 7777] {
            let arg = Term::int(arg);
            // JIT: native cross-module CallExt -> b:inc, then + 1000.
            let mut x = vec![Term::nil(); X_REG_SLAB];
            x[0] = arg.clone();
            let mut fcalls = 4000;
            let out = execute_jit(
                a_compiled.code_ptr,
                hot.clone(),
                1,
                &amod,
                &mut x,
                &bif,
                &mut fcalls,
                true,
                false,
                None,
                None,
            );
            let jit = match out {
                dreamvm_interp::LeafJitOutcome::Ran(Ok(t)) => t,
                _ => panic!("JIT a:hot({arg:?}) native cross-module run did not return Ran(Ok)"),
            };
            let want = interp_oracle(&omod, &o_hot, std::slice::from_ref(&arg), &bif);
            assert_eq!(
                jit, want,
                "JIT cross-module a:hot({arg:?}) must equal interpreter oracle"
            );
        }
    }

    /// A TAIL cross-module `CallExtOnly`: the caller `a:hot(X) = b:double(X)` --
    /// the callee's result IS the caller's result (no continuation). The native
    /// lowering emits an epoch-guarded native call followed by an unconditional
    /// return of the callee status. Oracle: `o:hot(X) = o:local_double(X)`.
    #[test]
    fn callext_native_tail_call_matches_interp() {
        let table = AtomTable::default();
        let bif = Arc::new(BifTable::new());
        let mut compiler = JitCompiler::new(Arc::clone(&bif)).expect("create JitCompiler");
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());

        let (bmod, b_name, double) = leaf_module(&table, "cxt_b", "double", 1, [], |_, []| {
            vec![
                Instruction::GcBif2 {
                    fail: Label(0),
                    live: 2,
                    bif: times(&bif),
                    a: Operand::Register(Register::X(0)),
                    b: lit!(Term::int(2)),
                    dst: Register::X(0),
                },
                Instruction::Return,
            ]
        });
        let b_compiled = compiler
            .compile_function(&bmod, double.clone(), 1)
            .expect("compile callee b:double/1");
        assert!(b_compiled.ext_callable);

        let mut ext_view = ExtView::new();
        let mut dispatch = DispatchTable::default();
        ext_view.insert(
            (b_name.atom().clone(), double.atom().clone(), 1),
            ExtTargetView::new(true).with_code_ptr(b_compiled.code_ptr),
        );

        let (amod, _a_name, hot) = leaf_module(
            &table,
            "cxt_a",
            "hot",
            1,
            ["cxt_b", "double"],
            |_, [callee_module, callee_function]| {
                vec![Instruction::CallExtOnly {
                    arity: 1,
                    dest: ExtFunc {
                        module: *callee_module,
                        function: *callee_function,
                        arity: 1,
                        bif_slot: None,
                    },
                }]
            },
        );
        let a_compiled = compiler
            .compile_function_with_ext(&amod, hot.clone(), 1, &ext_view, &epoch, &mut dispatch)
            .expect("compile caller a:hot/1 (tail CallExtOnly) with the ext view");
        assert!(
            a_compiled.has_ext_calls,
            "a:hot/1 must have native-lowered its tail CallExtOnly"
        );

        let (omod, _o_name, o_hot) = leaf_module(
            &table,
            "cxt_o",
            "hot",
            1,
            ["local_double"],
            |image, [local_double]| {
                vec![
                    Instruction::CallOnly {
                        arity: 1,
                        label: Label(4),
                    },
                    Instruction::Label { n: 3 },
                    Instruction::FuncInfo {
                        module: image
                            .locus_of(&"cxt_o".parse().expect("oracle module"))
                            .expect("oracle module locus"),
                        function: *local_double,
                        arity: 1,
                    },
                    Instruction::Label { n: 4 },
                    Instruction::GcBif2 {
                        fail: Label(0),
                        live: 2,
                        bif: times(&bif),
                        a: Operand::Register(Register::X(0)),
                        b: lit!(Term::int(2)),
                        dst: Register::X(0),
                    },
                    Instruction::Return,
                ]
            },
        );

        for &arg in &[21_i64, 0, -50, 333] {
            let arg = Term::int(arg);
            let mut x = vec![Term::nil(); X_REG_SLAB];
            x[0] = arg.clone();
            let mut fcalls = 4000;
            let out = execute_jit(
                a_compiled.code_ptr,
                hot.clone(),
                1,
                &amod,
                &mut x,
                &bif,
                &mut fcalls,
                true,
                false,
                None,
                None,
            );
            let jit = match out {
                dreamvm_interp::LeafJitOutcome::Ran(Ok(t)) => t,
                _ => {
                    panic!("JIT a:hot({arg:?}) native tail cross-module run did not return Ran(Ok)")
                }
            };
            let want = interp_oracle(&omod, &o_hot, std::slice::from_ref(&arg), &bif);
            assert_eq!(
                jit, want,
                "JIT cross-module tail a:hot({arg:?}) must equal interpreter oracle"
            );
        }
    }

    /// MULTIPLE cross-module `CallExt` sites in ONE acyclic head (the shape the
    /// `jit_callext_native_a:hot/1` bench workload exercises): `a:hot(X)` makes
    /// three chained cross-module calls to `b:add/2`, each result feeding the
    /// next. All three sites must native-lower and the continuations between them
    /// must thread the X0 result correctly. Oracle: the same-module equivalent.
    #[test]
    fn callext_native_multiple_sites_match_interp() {
        let table = AtomTable::default();
        let bif = Arc::new(BifTable::new());
        let mut compiler = JitCompiler::new(Arc::clone(&bif)).expect("create JitCompiler");
        let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());

        let (bmod, b_name, add) = leaf_module(&table, "cxm_b", "add", 2, [], |_, []| {
            vec![
                Instruction::GcBif2 {
                    fail: Label(0),
                    live: 3,
                    bif: plus(&bif),
                    a: Operand::Register(Register::X(0)),
                    b: Operand::Register(Register::X(1)),
                    dst: Register::X(0),
                },
                Instruction::Return,
            ]
        });
        let b_compiled = compiler
            .compile_function(&bmod, add.clone(), 2)
            .expect("compile callee b:add/2");
        assert!(b_compiled.ext_callable);

        let mut ext_view = ExtView::new();
        let mut dispatch = DispatchTable::default();
        ext_view.insert(
            (b_name.atom().clone(), add.atom().clone(), 2),
            ExtTargetView::new(true).with_code_ptr(b_compiled.code_ptr),
        );

        let set_x1 = |n: i64| Instruction::Move {
            src: lit!(Term::int(n)),
            dst: Register::X(1),
        };
        let (amod, _a_name, hot) = leaf_module(
            &table,
            "cxm_a",
            "hot",
            1,
            ["cxm_b", "add"],
            |_, [callee_module, callee_function]| {
                let dest = || ExtFunc {
                    module: *callee_module,
                    function: *callee_function,
                    arity: 2,
                    bif_slot: None,
                };
                vec![
                    set_x1(1),
                    Instruction::CallExt {
                        arity: 2,
                        dest: dest(),
                    },
                    set_x1(2),
                    Instruction::CallExt {
                        arity: 2,
                        dest: dest(),
                    },
                    set_x1(3),
                    Instruction::CallExt {
                        arity: 2,
                        dest: dest(),
                    },
                    Instruction::Return,
                ]
            },
        );
        let a_compiled = compiler
            .compile_function_with_ext(&amod, hot.clone(), 1, &ext_view, &epoch, &mut dispatch)
            .expect("compile caller a:hot/1 with multiple ext sites");
        assert!(
            a_compiled.has_ext_calls,
            "a:hot/1 must have native-lowered all three CallExt sites"
        );

        // Oracle: same-module o:hot(X) -> ((local_add(X,1), 2), 3) = X + 6.
        let (o_image, [o_name, o_hot, local_add]) =
            super::portable_atom_image(["cxm_o", "hot", "local_add"]);
        let instrs = vec![
            Instruction::Label { n: 1 },
            Instruction::FuncInfo {
                module: o_name,
                function: o_hot,
                arity: 1,
            },
            Instruction::Label { n: 2 },
            set_x1(1),
            Instruction::Call {
                arity: 2,
                label: Label(6),
            },
            set_x1(2),
            Instruction::Call {
                arity: 2,
                label: Label(6),
            },
            set_x1(3),
            Instruction::Call {
                arity: 2,
                label: Label(6),
            },
            Instruction::Return,
            // local_add/2: X0 = X0 + X1.
            Instruction::Label { n: 5 },
            Instruction::FuncInfo {
                module: o_name,
                function: local_add,
                arity: 2,
            },
            Instruction::Label { n: 6 },
            Instruction::GcBif2 {
                fail: Label(0),
                live: 3,
                bif: plus(&bif),
                a: Operand::Register(Register::X(0)),
                b: Operand::Register(Register::X(1)),
                dst: Register::X(0),
            },
            Instruction::Return,
        ];
        let offsets = offsets_by_scan(&instrs);
        let omod = DreamModule::with_defaults(
            o_image,
            o_name,
            vec![
                FunctionIr {
                    name: o_hot,
                    arity: 1,
                    entry: Label(2),
                },
                FunctionIr {
                    name: local_add,
                    arity: 2,
                    entry: Label(6),
                },
            ],
            instrs,
            offsets,
        );
        let omod = activate(omod);
        let o_hot = activated_atom(&omod, o_hot);

        for &arg in &[10_i64, 0, -3, 500] {
            let arg = Term::int(arg);
            let mut x = vec![Term::nil(); X_REG_SLAB];
            x[0] = arg.clone();
            let mut fcalls = 4000;
            let out = execute_jit(
                a_compiled.code_ptr,
                hot.clone(),
                1,
                &amod,
                &mut x,
                &bif,
                &mut fcalls,
                true,
                false,
                None,
                None,
            );
            let jit = match out {
                dreamvm_interp::LeafJitOutcome::Ran(Ok(t)) => t,
                _ => {
                    panic!("JIT a:hot({arg:?}) multi-site cross-module run did not return Ran(Ok)")
                }
            };
            let want = interp_oracle(&omod, &o_hot, std::slice::from_ref(&arg), &bif);
            assert_eq!(
                jit, want,
                "JIT multi-site cross-module a:hot({arg:?}) must equal interpreter oracle"
            );
        }
    }
}
