//! #207 -- JIT Tier-1 reduction accounting differential.
//!
//! The interpreter charges `StandardCost::cost` against `fcalls` for every
//! instruction it executes (its main dispatch loop) and yields when the budget
//! is spent. A JIT'd leaf / acyclic region must consume the SAME reductions, or
//! a process that routes calls through the JIT under-charges -- yielding at the
//! wrong budget (a scheduler-fairness + `process_info(reductions)` divergence).
//! The self-tail loop (S3b) already charges per iteration; this pins the
//! generalisation to a plain acyclic region.
//!
//! The oracle is the interpreter: we run an identical straight-line leaf through
//! (a) a real interpreter `Dispatcher` slot and (b) the native JIT via
//! `execute_jit`, seed BOTH with the same reduction budget, and assert the
//! reductions CONSUMED are identical. A straight-line region executes every
//! instruction on the one path, so the JIT's entry-charge (the static
//! `StandardCost` sum over the region) equals the interpreter's per-instruction
//! charge exactly. Before the #207 fix the JIT consumed ZERO -- so the equality
//! (and the `> 0` guard) is the load-bearing regression check.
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
/// executed path is the whole region, so the interpreter's dynamic per-op charge
/// equals the JIT's static region charge.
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

/// Reductions the INTERPRETER charges to run `leaf(arg)` from its entry, measured
/// by draining a real preemptible `Dispatcher` slot seeded with `budget`.
fn interp_reductions(
    module: &DreamModule,
    func: &dreamvm_term::AtomIndex,
    arg: Term,
    bif: &BifTable,
    budget: i32,
) -> (Term, i32) {
    let node = "nonode@nohost"
        .parse::<erly_symbols::Atom>()
        .expect("node atom");
    let pid = dreamvm_term::Pid(erly_symbols::Pid::new(node, 0, 0, 0));
    let mut process = dreamvm_interp::Process::new(pid);
    process.set_args(&[arg]);
    process.ip = module.resolve_function(func, 1).expect("resolve entry");
    process.fcalls = budget;
    let r = dreamvm_interp::Dispatcher::new(&mut process, module, bif, None)
        .with_preemptible(true)
        .run()
        .expect("interp leaf must complete in one slot");
    (r, budget - process.fcalls)
}

/// Reductions the JIT charges to run the compiled `leaf(arg)`, measured by
/// threading `budget` through `execute_jit`'s `fcalls` and diffing.
fn jit_reductions(
    module: &DreamModule,
    func: &dreamvm_term::AtomIndex,
    arg: Term,
    bif: &BifTable,
    budget: i32,
) -> (Term, i32) {
    let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("create JitCompiler");
    let compiled = compiler
        .compile_function(module, func.clone(), 1)
        .expect("straight-line leaf must JIT-compile");

    let mut x_regs = vec![Term::nil(); X_REG_SLAB];
    x_regs[0] = arg;
    let mut fcalls = budget;
    let outcome = execute_jit(
        compiled.code_ptr,
        func.clone(),
        1,
        module,
        &mut x_regs,
        bif,
        &mut fcalls,
        false,
    );
    let result = match outcome {
        dreamvm_interp::LeafJitOutcome::Ran(r) => r.expect("leaf result"),
        _ => panic!("expected LeafJitOutcome::Ran (a straight-line leaf must run natively)"),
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
        let arg = Term::int(10);

        let (interp_val, interp_reds) =
            interp_reductions(&module, &func, arg.clone(), &bif, budget);
        let (jit_val, jit_reds) = jit_reductions(&module, &func, arg, &bif, budget);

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

        // The load-bearing #207 assertion: identical reduction consumption. Before
        // the fix the JIT consumed 0; now it charges the region's `StandardCost`
        // sum, which for a straight-line region equals the interpreter's dynamic
        // per-instruction charge exactly.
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
