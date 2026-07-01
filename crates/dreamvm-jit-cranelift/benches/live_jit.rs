//! Live-path A/B: the SEAM, not `run_or_interpret`.
//!
//! `arith_jit`'s `chain` bench compares `call_function` (interp) against
//! `run_or_interpret` (JIT) -- two different INVOCATION paths, so its raw ratio
//! is confounded by `call_function`'s ~20us process setup (the clean signal
//! there is the per-op SLOPE, ~13x). This bench instead measures the LIVE
//! `op_call` seam end-to-end: ONE workload, `call_function(caller/0)` where
//! `caller/0` makes a local `Call` to a multi-op leaf `chain/2`. The SAME
//! invocation runs both ways -- interp when no JIT factory is registered (the
//! seam is a no-op), JIT once `register_leaf_jit_factory` installs the Cranelift
//! hook. So the DIFFERENCE isolates the in-loop interp body of `chain` vs its
//! JIT'd execution: the real per-CALL win the S7 integration delivers.
//!
//! The factory is process-wide + permanent (OnceLock), which is why this lives
//! in its OWN bench binary: the interp leg MUST run before registration, and a
//! shared binary would let registration corrupt other benches' interp legs.
//! Order here is guaranteed: `bench_live` runs the interp `bench_function` to
//! completion, THEN registers, THEN the JIT `bench_function`.
//!
//! Run with:
//!   cargo bench -p dreamvm-jit-cranelift --bench live_jit --features unsafe-jit
//!
//! Without `unsafe-jit` the seam is compiled out, so both legs are interp (the
//! bench still runs; the ratio is ~1x -- only the feature build is meaningful).
//!
//! ## RESULT (2026-07-01, quiet host) -- the JIT is currently a NET LOSS here
//!
//! ```text
//! live_call/n32/interp  ~27.7 us      live_call/n32/jit  ~44.6 us   (1.6x SLOWER)
//! ```
//!
//! The per-op slope said ~13x; the LIVE seam says the JIT is **1.6x slower** for
//! a 32-op leaf. Root cause: `execute_jit` allocates a FRESH `Vec<Term>` of
//! `X_REG_COUNT` (1024) + a 256-slot `y_stack` ON EVERY CALL
//! (`compiler.rs::execute_jit`), whereas the interp path reuses the process's
//! existing registers (a `Call` is just a `ReturnFrame` push). That ~17 us
//! per-call frame-allocation overhead swamps the dispatch savings until the leaf
//! is large enough to amortise it -- break-even ~90 ops (17 us / ~0.3 us-saved
//! per op).
//!
//! **CONSEQUENCE: `unsafe-jit` is NOT CI-ready.** S7 is functionally complete +
//! correct + fast PER-OP, but the live integration loses on typical leaves. The
//! fix is to REUSE the running process's `x_regs`/`y_stack` as the `JitFrame`
//! (pass them into `execute_jit` instead of allocating) -- a focused ABI change,
//! the clear next S7 step -- or, as a stop-gap, gate JIT'ing on a min-leaf-size.
//! THIS is why the live-path A/B (not the per-op slope) is the ADR-0009 gate: it
//! catches the integration overhead the microbench cannot.

#![allow(missing_docs)]

use criterion::{Criterion, criterion_group, criterion_main};
use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    AtomLowerer, DreamModule, FunctionIr, Instruction, Label, LabelOffsets, Operand, Register,
    lower,
};
use dreamvm_loader::parse_beam;
use dreamvm_term::{AtomIndex, BifRef, Term};
use std::hint::black_box;

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> AtomIndex {
        self.0.intern(atom.as_str()).expect("intern must succeed")
    }
}

/// Lift the `erlang:'+'/2` `BifRef` out of `arith:add/2`'s `GcBif2`.
fn plus_bif_ref(atom_table: &AtomTable, bif_table: &BifTable) -> BifRef {
    let bytes = dreamvm_test_fixtures::fixture_bytes("arith");
    let repr = parse_beam(bytes).expect("parse arith.beam");
    let module = lower(&repr, &TableLowerer(atom_table), bif_table).expect("lower arith");
    for instr in &module.instructions {
        if let Instruction::GcBif2 { bif, .. } = instr {
            return *bif;
        }
    }
    panic!("arith.beam must contain a GcBif2 (erlang:'+'/2)");
}

/// One module with `caller/0` -> local `Call chain/2`, and `chain/2` = N adds.
/// `caller/0` sets X0=3, X1=4, calls `chain/2` (the JIT'd leaf), returns its
/// result (3 + 4*N). The `Call` is the seam hook point.
fn caller_and_chain(
    atom_table: &AtomTable,
    plus: BifRef,
    n_ops: usize,
) -> (DreamModule, AtomIndex) {
    let modname = atom_table.intern("livemod").expect("intern module");
    let caller = atom_table.intern("caller").expect("intern caller");
    let chain = atom_table.intern("chain").expect("intern chain");

    let mut instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: modname.clone(),
            function: caller.clone(),
            arity: 0,
        },
        Instruction::Label { n: 2 }, // caller entry
        Instruction::Move {
            src: Operand::Literal(Term::int(3)),
            dst: Register::X(0),
        },
        Instruction::Move {
            src: Operand::Literal(Term::int(4)),
            dst: Register::X(1),
        },
        Instruction::Call {
            arity: 2,
            label: Label(4),
        },
        Instruction::Return,
        Instruction::Label { n: 3 },
        Instruction::FuncInfo {
            module: modname.clone(),
            function: chain.clone(),
            arity: 2,
        },
        Instruction::Label { n: 4 }, // chain entry
    ];
    for _ in 0..n_ops {
        instrs.push(Instruction::GcBif2 {
            fail: Label(0),
            live: 2,
            bif: plus,
            a: Operand::Register(Register::X(0)),
            b: Operand::Register(Register::X(1)),
            dst: Register::X(0),
        });
    }
    instrs.push(Instruction::Return);

    let mut offsets = LabelOffsets::new();
    offsets.insert(Label(1), 0);
    offsets.insert(Label(2), 2);
    // L3 (chain FuncInfo) is at index 7 (0:L1,1:FI,2:L2,3:Move,4:Move,5:Call,6:Return,7:L3).
    offsets.insert(Label(3), 7);
    offsets.insert(Label(4), 9);
    let module = DreamModule::with_defaults(
        modname,
        vec![
            FunctionIr {
                name: caller.clone(),
                arity: 0,
                entry: Label(2),
            },
            FunctionIr {
                name: chain.clone(),
                arity: 2,
                entry: Label(4),
            },
        ],
        instrs,
        offsets,
    );
    (module, caller)
}

fn bench_live(c: &mut Criterion) {
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let plus = plus_bif_ref(&atom_table, &bif_table);

    let n = 32usize;
    let (module, caller) = caller_and_chain(&atom_table, plus, n);
    let expected = Term::int(3 + 4 * n as i64);

    // INTERP leg FIRST -- no factory registered, so the op_call seam is a no-op.
    c.bench_function("live_call/n32/interp", |b| {
        b.iter(|| {
            let r =
                dreamvm_interp::call_function(&module, caller.clone(), black_box(&[]), &bif_table);
            debug_assert_eq!(r.unwrap(), expected);
        });
    });

    // Install the real Cranelift hook (process-wide, permanent).
    #[cfg(feature = "unsafe-jit")]
    dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);

    // JIT leg -- the seam now routes chain/2 through Cranelift (criterion's
    // warm-up runs past the hotness threshold, so the measured phase is JIT'd).
    c.bench_function("live_call/n32/jit", |b| {
        b.iter(|| {
            let r =
                dreamvm_interp::call_function(&module, caller.clone(), black_box(&[]), &bif_table);
            debug_assert_eq!(r.unwrap(), expected);
        });
    });
}

criterion_group!(benches, bench_live);
criterion_main!(benches);
