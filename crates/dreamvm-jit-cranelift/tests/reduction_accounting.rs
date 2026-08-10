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
//!     pre-CFG entry-sum summed only the head slice and under-charged);
//!   * a BRANCHY self-tail LOOP (S3b), where each iteration charges only its taken
//!     arm -- not the flat whole-body `iter_cost` per backedge, which over-charged
//!     the un-taken arm every iteration and compounded the divergence.
//!
//! Before the #207 CFG-aware fix the JIT charged the static entry-sum, which
//! over-charged a branch by its un-taken arm and under-charged an inlined subtree
//! by the un-summed callee body -- both of which these differentials pin.
#![cfg(feature = "unsafe-jit")]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    AtomLowerer, DreamModule, FunctionIr, Instruction, Label, Operand, Register, lower,
};
use dreamvm_jit_cranelift::{JitCompiler, execute_jit};
use dreamvm_loader::parse_beam;
use dreamvm_term::{AtomIndex, Term};

macro_rules! lit {
    ($term:expr) => {
        Operand::Literal(dreamvm_term::OffHeapTerm::detach(&$term))
    };
}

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
            b: lit!(Term::int(1)),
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
    let pid = dreamvm_term::Pid::external(erly_symbols::Pid::new(node, 0, 0, 0));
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
        None,
        &mut x_regs,
        bif,
        &mut fcalls,
        false,
        false,
        None,
        None,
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

    // Sweep several region sizes: the charge must match the interpreter at every
    // size, and (since reductions are charged per call, not per instruction) must
    // be the SAME at every size.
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
        // And the charge is INVARIANT in the region's size. A reduction is a
        // call, not an instruction, so `n` extra guard-BIF increments add
        // nothing: the region's only call boundary is its `Return`. Pinning the
        // invariance is what pins the model -- the earlier `jit_reds >= n`
        // asserted the per-instruction charging that OTP does not do.
        assert_eq!(
            jit_reds, 1,
            "n={n}: a straight-line leaf charges exactly its one `Return`, \
             however many non-call instructions the body holds"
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
                b: lit!(Term::int(1)),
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
    use dreamvm_interp::{CostModel, StandardCost};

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

    // The load-bearing gap: each branch charges strictly LESS than the static
    // sum over the whole body. Reductions are charged per call, so what
    // separates the two models here is not arm length in instructions (the
    // increments are guard BIFs and charge nothing on either) but the second
    // arm's `Return`: a taken path crosses ONE call boundary, the static
    // both-arms sum counts TWO. Charge the static sum and this fails, and the
    // per-branch equalities above fail with it.
    let (_, pass_reds) = jit_reductions(&module, &func, &pass_args, 2, &bif, budget);
    let (_, fail_reds) = jit_reductions(&module, &func, &fail_args, 2, &bif, budget);
    let static_both_arms: i32 = module
        .instructions
        .iter()
        .map(|i| StandardCost::cost(i) as i32)
        .sum();
    assert_eq!(static_both_arms, 2, "one `Return` per arm, nothing else");
    assert!(
        pass_reds < static_both_arms && fail_reds < static_both_arms,
        "each taken path must charge strictly below the static both-arms sum \
         (pass={pass_reds}, fail={fail_reds}, static={static_both_arms}); an \
         over-charging static sum would tie them at {static_both_arms}"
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
            b: lit!(Term::int(1)),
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

/// Build a BRANCHY self-tail LOOP `redmod_loop:loop/2(counter, acc)`.
///
/// Each iteration branches on `counter < threshold`: the LONG arm (taken when
/// `counter < threshold`) runs `long_incs` increments of `acc`, the SHORT arm
/// (`counter >= threshold`) runs `short_incs`. Both arms then decrement `counter`
/// and self-tail-call `loop/2`; the base case (`counter == 0`) returns `acc`.
///
/// The two arms have DIFFERENT lengths, so a flat per-backedge `iter_cost` (the
/// whole-body `StandardCost` sum, both arms) over-charges the un-taken arm EVERY
/// iteration -- a divergence that COMPOUNDS over the loop. The CFG-exact per-block
/// charge bills only the taken arm each iteration, matching the interpreter.
///
/// `Jump` is JIT-unsupported, so the two arms cannot merge at a join label --
/// each ends in its OWN self-tail `CallOnly` backedge (both admitted as S3b
/// backedges to the same header, arity + Y-empty match).
///
/// Layout (X0 = counter, X1 = acc):
///   L2 (header): is_eq_exact fail=L3 {counter, 0}    ; counter == 0?
///                Move acc -> X0; Return                ; base case: return acc
///   L3:          is_lt fail=L5 {counter, threshold}    ; counter < threshold?
///                Bif2 + acc,1 -> acc   (x `long_incs`) ; LONG arm (fall-through)
///                Bif2 - counter,1 -> counter
///                CallOnly loop/2 (L2)                   ; backedge
///   L5:          Bif2 + acc,1 -> acc   (x `short_incs`); SHORT arm (is_lt fail)
///                Bif2 - counter,1 -> counter
///                CallOnly loop/2 (L2)                   ; backedge
fn branchy_loop_fn(
    table: &AtomTable,
    bif: &BifTable,
    long_incs: usize,
    short_incs: usize,
    threshold: i64,
) -> (DreamModule, dreamvm_term::AtomIndex) {
    let module_atom = table.intern("redmod_loop").expect("intern module");
    let func_atom = table.intern("loop").expect("intern func");
    let plus = bif.lookup("erlang", "+", 2).expect("erlang:+/2 registered");
    let minus = bif.lookup("erlang", "-", 2).expect("erlang:-/2 registered");
    // acc (X1) += 1, `count` times.
    let inc_acc = |instrs: &mut Vec<Instruction>, count: usize| {
        for _ in 0..count {
            instrs.push(Instruction::Bif2 {
                fail: Label(0),
                bif: plus,
                a: Operand::Register(Register::X(1)),
                b: lit!(Term::int(1)),
                dst: Register::X(1),
            });
        }
    };
    // counter (X0) -= 1, then self-tail-call loop/2 (the S3b backedge to L2).
    let dec_and_loop = |instrs: &mut Vec<Instruction>| {
        instrs.push(Instruction::Bif2 {
            fail: Label(0),
            bif: minus,
            a: Operand::Register(Register::X(0)),
            b: lit!(Term::int(1)),
            dst: Register::X(0),
        });
        instrs.push(Instruction::CallOnly {
            label: Label(2),
            arity: 2,
        });
    };

    let mut instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: module_atom.clone(),
            function: func_atom.clone(),
            arity: 2,
        },
        // L2: loop header. counter == 0 -> base case (fall-through); else L3.
        Instruction::Label { n: 2 },
        Instruction::IsEqExact {
            fail: Label(3),
            a: Operand::Register(Register::X(0)),
            b: lit!(Term::int(0)),
        },
        Instruction::Move {
            src: Operand::Register(Register::X(1)),
            dst: Register::X(0),
        },
        Instruction::Return,
        // L3: counter != 0. counter < threshold -> LONG arm (fall-through); else L5.
        Instruction::Label { n: 3 },
        Instruction::IsLt {
            fail: Label(5),
            a: Operand::Register(Register::X(0)),
            b: lit!(Term::int(threshold)),
        },
    ];
    inc_acc(&mut instrs, long_incs);
    dec_and_loop(&mut instrs);
    instrs.push(Instruction::Label { n: 5 });
    inc_acc(&mut instrs, short_incs);
    dec_and_loop(&mut instrs);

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

/// The core of THIS lane: a JIT'd self-tail LOOP with a BRANCHY body charges each
/// iteration's TAKEN arm ONLY, matching the interpreter EXACTLY over N iterations
/// -- not the flat `iter_cost * N` that bills the un-taken arm every iteration.
///
/// The loop runs to completion within the budget (no yield -- both the interp and
/// the JIT return a value), so the reductions CONSUMED equal the sum of every
/// executed instruction on the actual per-iteration path. `counter` counts down
/// from 6; with `threshold = 3` the counters {6,5,4,3} take the SHORT arm and
/// {2,1} the LONG arm, so BOTH arms are exercised with DIFFERENT per-iteration
/// costs -- exactly the case the old whole-body `iter_cost` over-charged.
///
/// Load-bearing: revert the per-block loop charge (restore the flat `iter_cost`
/// backedge decrement) and this `assert_eq!(j_reds, i_reds)` FAILS -- the JIT then
/// charges `iter_cost * iterations` (both arms every iteration), strictly more than
/// the interpreter's taken-arm-only sum.
#[test]
fn jit_branchy_loop_body_charges_only_the_taken_arm_each_iteration() {
    use dreamvm_interp::{CostModel, StandardCost};

    let table = AtomTable::default();
    let bif = BifTable::new();
    // Large budget: the loop runs to completion (no yield), so the consumed
    // reductions are the full per-iteration taken-path sum over all iterations.
    let budget = 100_000;
    let long_incs = 5;
    let short_incs = 1;
    let threshold = 3;
    let (module, func) = branchy_loop_fn(&table, &bif, long_incs, short_incs, threshold);

    // counter = 6 down to 0 (6 iterations, then the base case).
    let args = [Term::int(6), Term::int(0)];
    let (i_val, i_reds) = interp_reductions(&module, &func, &args, 2, &bif, budget);
    let (j_val, j_reds) = jit_reductions(&module, &func, &args, 2, &bif, budget);

    // Result: acc = (short-arm count)*short_incs + (long-arm count)*long_incs.
    // counters {6,5,4,3} -> SHORT (>= threshold): 4 * 1 = 4;
    // counters {2,1}     -> LONG  (<  threshold): 2 * 5 = 10; total 14.
    assert_eq!(j_val, i_val, "loop: JIT result must equal interpreter");
    assert_eq!(
        j_val,
        Term::int(14),
        "acc = 4*short({short_incs}) + 2*long({long_incs}) = 14"
    );

    // THE load-bearing assertion: the JIT's per-iteration reduction charge equals
    // the interpreter's EXACTLY, even for a branchy loop body. Under the old flat
    // `iter_cost`-per-backedge this fails (it bills the un-taken arm each pass).
    assert_eq!(
        j_reds, i_reds,
        "self-tail loop: JIT reductions ({j_reds}) must equal interpreter \
         ({i_reds}) EXACTLY -- each iteration charges only its TAKEN arm, not the \
         whole-body iter_cost sum"
    );

    // Prove the gap is real: the flat whole-body `iter_cost` (the sum over BOTH
    // arms) times the iteration count is what the old backedge charged -- strictly
    // MORE than the CFG-exact taken-arm-only charge. If they were equal the test
    // would prove nothing.
    let iter_cost: i32 = module
        .instructions
        .iter()
        .map(|i| StandardCost::cost(i) as i32)
        .sum::<i32>()
        .max(1);
    let iterations = 6;
    assert!(
        j_reds < iter_cost * iterations,
        "CFG-exact loop charge ({j_reds}) must be strictly below the flat \
         iter_cost*iterations over-charge ({iter_cost}*{iterations}={}) -- the \
         un-taken arm was billed every iteration under the old model",
        iter_cost * iterations
    );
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
        // And the charge proves the callee body was spliced in. The head slice
        // alone ([L2, Call, Return]) crosses two call boundaries; the executed
        // path crosses three, because the callee's own `Return` is on it. The
        // pre-CFG entry-sum charged the head slice and stopped at 2. (It is the
        // callee's `Return`, not its increments, that carries the evidence now:
        // the increments are guard BIFs and charge nothing at any `m`.)
        assert_eq!(
            j_reds, 3,
            "m={m}: Call + the spliced callee's Return + the head's Return; \
             a head-only sum stops at 2"
        );
    }
}

// ---------------------------------------------------------------------------
// #148 -- RECURSION-mode reduction accounting differential (EXACT, CFG-aware).
//
// Non-tail self/mutual recursion (`fib`, `factorial`) runs in the JIT's Shape-1
// recursion mode. Before this fix that mode charged a flat `iter_cost` (the
// whole-body `StandardCost` sum) at EVERY native member-call -- the exact
// discredited whole-body charge the #207 CFG-aware fix removed from the S3b loop
// path, still live for non-tail recursion. It over-billed a multi-call / branchy
// recursive body, so a JIT'd recursion consumed MORE reductions than the
// interpreter and the divergence COMPOUNDED per activation (measured: fib/facto
// over-charged, the gap growing with N). That is a `process_info(reductions)` +
// scheduler-fairness divergence -- a BEAM-compat break.
//
// The fix routes recursion mode through the SAME per-block CFG-exact charge as
// every other JIT path: each activation decrements `frame.fcalls` by the
// `StandardCost` of the instructions on its TAKEN path, the member-`Call` (cost 1)
// included, and the call site merely CHECKS the budget for the unwind. Because the
// interpreter charges the same per-instruction cost and yields the same way, a
// recursion that completes natively in one burst (no yield boundary) consumes
// EXACTLY the interpreter's reductions. This differential pins that: revert the
// fix (restore the flat `iter_cost`-per-call charge) and `assert_eq!` FAILS.
// ---------------------------------------------------------------------------

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> AtomIndex {
        self.0.intern(atom.as_str()).expect("intern must succeed")
    }
}

fn load_fixture(name: &str, atoms: &AtomTable, bif: &BifTable) -> DreamModule {
    let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).expect("parse_beam");
    lower(&repr, &TableLowerer(atoms), bif).expect("lower")
}

/// A JIT'd NON-TAIL RECURSION charges EXACTLY the interpreter's reductions when it
/// completes natively (one burst, no yield boundary). `fib` (doubly-recursive --
/// the flat `iter_cost` over-charged it worst) and `factorial` (single-recursive,
/// bignum-boxing tail) both admit recursion mode; a huge budget lets `execute_jit`
/// run the whole recursion natively so the consumed reductions are the exact sum of
/// every executed instruction -- which must equal the interpreter's on the same
/// path. The depths stay under the native Y-slab bound (256) and in fixnum/i64
/// range (no spec-miss unwind), so the run is a clean native completion.
#[test]
fn jit_recursion_charges_same_reductions_as_interpreter() {
    let atoms = AtomTable::default();
    let bif = BifTable::new();
    let budget = 100_000_000; // huge: complete natively in one burst, no yield

    let fib_mod = load_fixture("fib", &atoms, &bif);
    let fib = atoms.intern("fib").expect("fib");
    let fact_mod = load_fixture("factorial", &atoms, &bif);
    let fact = atoms.intern("fact").expect("fact");

    // fib(N): N <= 20 keeps every intermediate in fixnum/i64 range and depth
    // <= 20 (< the 256 slab bound), so it completes natively.
    //
    // The ceiling is 20 rather than 25 because the budget is no longer the only
    // thing that ends an interpreter slot. Reductions are charged per call, so a
    // huge budget no longer implies a huge instruction allowance, and the
    // interpreter's `SLOT_STEP_CAP` ends a slot after 500,000 dispatched
    // instructions whatever the budget says. `fib(25)` is roughly a quarter of a
    // million calls and dispatches several times that many instructions, so the
    // interpreter half of the differential yields mid-recursion and there is no
    // single-burst total to compare. `fib(20)` stays well inside the cap.
    for n in [0i64, 1, 5, 10, 18, 20] {
        let args = [Term::int(n)];
        let (iv, ir) = interp_reductions(&fib_mod, &fib, &args, 1, &bif, budget);
        let (jv, jr) = jit_reductions(&fib_mod, &fib, &args, 1, &bif, budget);
        assert_eq!(jv, iv, "fib({n}): JIT value must equal interpreter");
        assert_eq!(
            jr, ir,
            "fib({n}): JIT reductions ({jr}) must equal interpreter ({ir}) EXACTLY \
             -- recursion mode now charges CFG-exact per block, not a flat \
             iter_cost per call (the #148 recursion-deopt reduction cliff)"
        );
    }

    // factorial(N): N <= 20 stays under the i64 overflow (20! = 2.4e18 < i64::MAX),
    // so the native Mul never spec-miss-unwinds; store_int boxes the bignum exactly
    // as the interpreter does. Depth <= 20 < slab bound. Native completion.
    for n in [0i64, 1, 5, 12, 20] {
        let args = [Term::int(n)];
        let (iv, ir) = interp_reductions(&fact_mod, &fact, &args, 1, &bif, budget);
        let (jv, jr) = jit_reductions(&fact_mod, &fact, &args, 1, &bif, budget);
        assert_eq!(jv, iv, "fact({n}): JIT value must equal interpreter");
        assert_eq!(
            jr, ir,
            "fact({n}): JIT reductions ({jr}) must equal interpreter ({ir}) EXACTLY"
        );
    }
}
