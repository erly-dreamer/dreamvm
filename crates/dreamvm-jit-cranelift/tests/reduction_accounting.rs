//! #207 -- JIT reduction accounting differential (EXACT, CFG-aware).
//!
//! The interpreter charges `StandardCost::cost` against `fcalls` for every
//! instruction it dispatches (its main dispatch loop) and yields when the budget
//! is spent. A JIT'd acyclic region must consume the SAME reductions on the SAME
//! executed path, or a process routing calls through the JIT diverges from the
//! interpreter (a scheduler-fairness + `process_info(reductions)` divergence).
//!
//! The oracle is the interpreter: each test runs an identical region through (a) a
//! real preemptible interpreter `Dispatcher` slot and (b) the native JIT via
//! `execute_jit`, seeds BOTH with the same reduction budget, and asserts the
//! reductions CONSUMED are identical. The JIT charges PER BASIC BLOCK on the taken
//! path (`compiler.rs::charge_reductions`), so the equality holds EXACTLY -- not
//! just for a straight-line region but for:
//!   * a STRAIGHT-LINE leaf (one path == the whole region);
//!   * a BRANCHY region, where only the TAKEN arm is charged (the two arms are
//!     deliberately different lengths, so the pre-CFG static both-arms sum would
//!     fail the per-branch equality);
//!   * an S3a-INLINED-callee head, where the spliced callee body IS charged (the
//!     pre-CFG entry-sum summed only the head slice and under-charged).
//! Before the #207 CFG-aware fix the JIT charged the static entry-sum, which
//! over-charged a branch by its un-taken arm and under-charged an inlined subtree
//! by the un-summed callee body -- both of which these differentials pin.
#![cfg(feature = "unsafe-jit")]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, Operand, Register};
use dreamvm_jit_cranelift::{JitCompiler, execute_jit};
use dreamvm_term::Term;

/// The X-register slab the JIT frame requires (matches `frame::X_REG_COUNT`,
/// which is crate-private). `execute_jit` debug-asserts `x_regs.len() >= 1024`.
const X_REG_SLAB: usize = 1024;

/// Build a straight-line leaf `m:leaf/1` whose body is `n` chained
/// `X0 = X0 + 1` (`erlang:+/2`) increments, then `Return`. No branches: the one
/// executed path is the whole region, so the interpreter's per-op charge equals
/// the JIT's per-block charge over the same single path.
fn straight_line_leaf(
    table: &AtomTable,
    bif: &BifTable,
    n: usize,
) -> (DreamModule, dreamvm_term::AtomIndex) {
    let module_atom = table.intern("redmod").expect("intern module");
    let func_atom = table.intern("leaf").expect("intern func");
    let plus = bif.lookup("erlang", "+", 2).expect("erlang:+/2 registered");

    let mut instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom.clone(),
            function: func_atom.clone(),
            arity: 1,
        },
        Instruction::Label { n: 2 },
    ];
    for _ in 0..n {
        instrs.push(Instruction::Bif2 {
            fail: Label(0),
            bif: plus,
            a: Operand::Register(Register::X(0)),
            b: Operand::Literal(Term::int(1)),
            dst: Register::X(0),
        });
    }
    instrs.push(Instruction::Return);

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

/// Reductions the INTERPRETER charges to run `func(args)` from its entry,
/// measured by draining a real preemptible `Dispatcher` slot seeded with
/// `budget`. The interpreter is the oracle: it charges `StandardCost::cost`
/// against `fcalls` for every instruction it dispatches on the taken path.
fn interp_reductions(
    module: &DreamModule,
    func: &dreamvm_term::AtomIndex,
    args: &[Term],
    arity: u32,
    bif: &BifTable,
    budget: i32,
) -> (Term, i32) {
    let node = "nonode@nohost"
        .parse::<erly_symbols::Atom>()
        .expect("node atom");
    let pid = dreamvm_term::Pid(erly_symbols::Pid::new(node, 0, 0, 0));
    let mut process = dreamvm_interp::Process::new(pid);
    process.set_args(args);
    process.ip = module.resolve_function(func, arity).expect("resolve entry");
    process.fcalls = budget;
    let r = dreamvm_interp::Dispatcher::new(&mut process, module, bif, None)
        .with_preemptible(true)
        .run()
        .expect("interp region must complete in one slot");
    (r, budget - process.fcalls)
}

/// Reductions the JIT charges to run compiled `func(args)`, measured by threading
/// `budget` through `execute_jit`'s `fcalls` and diffing. Panics if the region
/// did not run natively (a `LeafJitOutcome::Ran`), so a regression that stops it
/// compiling surfaces here instead of degrading the differential to interp-only.
fn jit_reductions(
    module: &DreamModule,
    func: &dreamvm_term::AtomIndex,
    args: &[Term],
    arity: u32,
    bif: &BifTable,
    budget: i32,
) -> (Term, i32) {
    let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("create JitCompiler");
    let compiled = compiler
        .compile_function(module, func.clone(), arity)
        .expect("region must JIT-compile");

    let mut x_regs = vec![Term::nil(); X_REG_SLAB];
    for (i, a) in args.iter().enumerate() {
        x_regs[i] = a.clone();
    }
    let mut fcalls = budget;
    let outcome = execute_jit(
        compiled.code_ptr,
        func.clone(),
        arity,
        module,
        &mut x_regs,
        bif,
        &mut fcalls,
        false,
    );
    let result = match outcome {
        dreamvm_interp::LeafJitOutcome::Ran(r) => r.expect("region result"),
        _ => panic!("expected LeafJitOutcome::Ran (an acyclic region must run natively)"),
    };
    (result, budget - fcalls)
}

#[test]
fn jit_leaf_charges_same_reductions_as_interpreter() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    let budget = 4000;

    // Sweep several region sizes: the charge must track the executed op count and
    // match the interpreter at every size (not merely be non-zero).
    for n in [1usize, 3, 8, 32] {
        let (module, func) = straight_line_leaf(&table, &bif, n);
        let args = [Term::int(10)];

        let (interp_val, interp_reds) = interp_reductions(&module, &func, &args, 1, &bif, budget);
        let (jit_val, jit_reds) = jit_reductions(&module, &func, &args, 1, &bif, budget);

        // Same answer (sanity: the leaf actually ran both ways).
        assert_eq!(
            jit_val, interp_val,
            "n={n}: JIT result must equal interpreter result"
        );
        assert_eq!(
            jit_val,
            Term::int(10 + n as i64),
            "n={n}: 10 + n increments"
        );

        // The load-bearing #207 assertion: identical reduction consumption. The JIT
        // charges each instruction's `StandardCost` per-block; for a straight-line
        // region (one path) that equals the interpreter's per-instruction charge
        // exactly.
        assert!(
            jit_reds > 0,
            "n={n}: a JIT'd leaf must CHARGE reductions (was 0 pre-#207)"
        );
        assert_eq!(
            jit_reds, interp_reds,
            "n={n}: JIT reductions ({jit_reds}) must equal interpreter reductions \
             ({interp_reds}) -- the #207 accounting differential"
        );
        // The charge tracks region size: a larger region charges strictly more.
        assert!(
            jit_reds >= n as i32,
            "n={n}: at least one reduction per increment op, got {jit_reds}"
        );
    }
}

/// Derive a `LabelOffsets` by scanning the instruction stream (mirrors the
/// loader's own label-offset pass), so a fixture does not hand-maintain offsets.
fn offsets_by_scan(instrs: &[Instruction]) -> dreamvm_ir::LabelOffsets {
    let mut o = dreamvm_ir::LabelOffsets::new();
    for (i, ins) in instrs.iter().enumerate() {
        if let Instruction::Label { n } = ins {
            o.insert(Label(*n), i);
        }
    }
    o
}

/// Build a BRANCHY leaf `redmod:branchy/2(a, b)` whose two arms have DIFFERENT
/// lengths, so an entry-static charge (the pre-CFG behaviour, which sums BOTH
/// arms) over-charges every branch by the un-taken arm.
///
/// Layout:
///   L2: is_lt fail=L4 {a, b}          ; guard, cost 0
///       Bif2 + a,1 -> a   (x `pass_incs`)   ; the LONG (taken when a < b) arm
///       Return
///   L4: Bif2 + a,1 -> a   (x `fail_incs`)   ; the SHORT (a >= b) arm
///       Return
///
/// `is_lt` takes the pass path (fall-through) when `a < b`, else branches to L4.
fn branchy_fn(
    table: &AtomTable,
    bif: &BifTable,
    pass_incs: usize,
    fail_incs: usize,
) -> (DreamModule, dreamvm_term::AtomIndex) {
    let module_atom = table.intern("redmod_branchy").expect("intern module");
    let func_atom = table.intern("branchy").expect("intern func");
    let plus = bif.lookup("erlang", "+", 2).expect("erlang:+/2 registered");
    let inc = |instrs: &mut Vec<Instruction>, count: usize| {
        for _ in 0..count {
            instrs.push(Instruction::Bif2 {
                fail: Label(0),
                bif: plus,
                a: Operand::Register(Register::X(0)),
                b: Operand::Literal(Term::int(1)),
                dst: Register::X(0),
            });
        }
    };

    let mut instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom.clone(),
            function: func_atom.clone(),
            arity: 2,
        },
        Instruction::Label { n: 2 },
        Instruction::IsLt {
            fail: Label(4),
            a: Operand::Register(Register::X(0)),
            b: Operand::Register(Register::X(1)),
        },
    ];
    inc(&mut instrs, pass_incs);
    instrs.push(Instruction::Return);
    instrs.push(Instruction::Label { n: 4 });
    inc(&mut instrs, fail_incs);
    instrs.push(Instruction::Return);

    let offsets = offsets_by_scan(&instrs);
    let module = DreamModule::with_defaults(
        module_atom,
        vec![FunctionIr {
            name: func_atom.clone(),
            arity: 2,
            entry: Label(2),
        }],
        instrs,
        offsets,
    );
    (module, func_atom)
}

/// A JIT'd BRANCHY region charges EXACTLY the taken arm's instructions -- equal to
/// the interpreter on EACH branch, not the sum of both arms. The two arms are
/// deliberately different lengths, so the pre-CFG static entry-sum (which charged
/// `pass_incs + fail_incs + structural` on every branch) would fail the per-branch
/// equality this asserts.
#[test]
fn jit_branchy_charges_only_the_taken_arm() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    let budget = 4000;
    // Long pass arm (5 increments) vs short fail arm (1 increment): a real
    // asymmetry the un-taken-arm over-charge would smear across both branches.
    let (module, func) = branchy_fn(&table, &bif, 5, 1);

    // a < b -> PASS arm (the 5-increment path). a = 3, b = 100.
    let pass_args = [Term::int(3), Term::int(100)];
    let (i_val, i_reds) = interp_reductions(&module, &func, &pass_args, 2, &bif, budget);
    let (j_val, j_reds) = jit_reductions(&module, &func, &pass_args, 2, &bif, budget);
    assert_eq!(j_val, i_val, "pass arm: JIT result must equal interpreter");
    assert_eq!(j_val, Term::int(3 + 5), "pass arm: 3 + 5 increments");
    assert_eq!(
        j_reds, i_reds,
        "pass arm: JIT reductions ({j_reds}) must equal interpreter ({i_reds}) \
         -- only the taken (long) arm is charged"
    );

    // a >= b -> FAIL arm (the 1-increment path). a = 100, b = 3.
    let fail_args = [Term::int(100), Term::int(3)];
    let (i_val, i_reds) = interp_reductions(&module, &func, &fail_args, 2, &bif, budget);
    let (j_val, j_reds) = jit_reductions(&module, &func, &fail_args, 2, &bif, budget);
    assert_eq!(j_val, i_val, "fail arm: JIT result must equal interpreter");
    assert_eq!(j_val, Term::int(100 + 1), "fail arm: 100 + 1 increment");
    assert_eq!(
        j_reds, i_reds,
        "fail arm: JIT reductions ({j_reds}) must equal interpreter ({i_reds}) \
         -- only the taken (short) arm is charged"
    );

    // The load-bearing asymmetry: the two branches charge DIFFERENT amounts. If
    // the charge were still the static both-arms sum, these would be equal (and
    // both would mismatch the interpreter above).
    let (_, pass_reds) = jit_reductions(&module, &func, &pass_args, 2, &bif, budget);
    let (_, fail_reds) = jit_reductions(&module, &func, &fail_args, 2, &bif, budget);
    assert!(
        pass_reds > fail_reds,
        "the long arm must charge strictly more than the short arm \
         (pass={pass_reds}, fail={fail_reds}); an over-charging static sum would tie them"
    );
}

/// Build a head `redmod_inline:head/1(a)` that CALLs an inlinable local leaf
/// `callee/1(x) = x + `M` increments`, then returns. S3a splices the callee body
/// into the head's native region, so the JIT must charge the SPLICED body too --
/// the pre-CFG entry-sum summed only the head slice ([L2, Call, Return]) and
/// under-charged by the whole callee body.
///
/// Layout:
///   head/1:  L2: Call callee/1 (L4); Return
///   callee/1: L4: Bif2 + x0,1 -> x0  (x `callee_incs`);  Return
fn inlined_callee_fn(
    table: &AtomTable,
    bif: &BifTable,
    callee_incs: usize,
) -> (DreamModule, dreamvm_term::AtomIndex) {
    let module_atom = table.intern("redmod_inline").expect("intern module");
    let head_atom = table.intern("head").expect("intern head");
    let callee_atom = table.intern("callee").expect("intern callee");
    let plus = bif.lookup("erlang", "+", 2).expect("erlang:+/2 registered");

    let mut instrs = vec![
        // head/1: call callee/1 (arg already in X0), return its result.
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom.clone(),
            function: head_atom.clone(),
            arity: 1,
        },
        Instruction::Label { n: 2 },
        Instruction::Call {
            arity: 1,
            label: Label(4),
        },
        Instruction::Return,
        // callee/1: X0 = X0 + callee_incs.
        Instruction::Label { n: 3 },
        Instruction::FuncInfo {
            module: module_atom.clone(),
            function: callee_atom.clone(),
            arity: 1,
        },
        Instruction::Label { n: 4 },
    ];
    for _ in 0..callee_incs {
        instrs.push(Instruction::Bif2 {
            fail: Label(0),
            bif: plus,
            a: Operand::Register(Register::X(0)),
            b: Operand::Literal(Term::int(1)),
            dst: Register::X(0),
        });
    }
    instrs.push(Instruction::Return);

    let offsets = offsets_by_scan(&instrs);
    let module = DreamModule::with_defaults(
        module_atom,
        vec![
            FunctionIr {
                name: head_atom.clone(),
                arity: 1,
                entry: Label(2),
            },
            FunctionIr {
                name: callee_atom,
                arity: 1,
                entry: Label(4),
            },
        ],
        instrs,
        offsets,
    );
    (module, head_atom)
}

/// A JIT'd head that S3a-INLINES a local callee charges the spliced callee body's
/// instructions too -- equal to the interpreter, which dispatches the callee's
/// body via the real `Call`. The pre-CFG entry-sum charged only the head slice and
/// under-charged by the callee body; this pins the exact match.
#[test]
fn jit_inlined_callee_charges_the_spliced_body() {
    let table = AtomTable::default();
    let bif = BifTable::new();
    let budget = 4000;

    for m in [1usize, 4, 16] {
        let (module, head) = inlined_callee_fn(&table, &bif, m);
        let args = [Term::int(10)];

        let (i_val, i_reds) = interp_reductions(&module, &head, &args, 1, &bif, budget);
        let (j_val, j_reds) = jit_reductions(&module, &head, &args, 1, &bif, budget);

        assert_eq!(j_val, i_val, "m={m}: JIT result must equal interpreter");
        assert_eq!(j_val, Term::int(10 + m as i64), "m={m}: 10 + m increments");
        assert_eq!(
            j_reds, i_reds,
            "m={m}: JIT reductions ({j_reds}) must equal interpreter ({i_reds}) \
             -- the inlined callee body IS charged"
        );
        // The inlined body dominates the charge: at least the callee's increments
        // plus the head's Call + both Returns + the two entry labels.
        assert!(
            j_reds >= m as i32 + 3,
            "m={m}: the charge must include the spliced callee body, got {j_reds}"
        );
    }
}
