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
//! ## SUPERSEDED (2026-07-18): the "net loss" conclusion below was a HARNESS
//! CONFOUND, not a real JIT property.
//!
//! This bench drove the JIT through per-iteration `call_function`, which (a)
//! deep-cloned the module every call (a ~40us floor, present already at the
//! 2026-07-01 measurement) and, after the per-VM code-load-epoch change
//! (`5a4dcad04`, 2026-07-13), (b) minted a fresh `CodeLoadEpoch` `Arc` per call
//! so the thread-local leaf-JIT cache saw a stale epoch (`Arc::ptr_eq` miss) and
//! Cranelift RECOMPILED the leaf every iteration. Both made the JIT leg measure
//! compile/setup cost, not execution. This file now pre-allocates a shared
//! `Arc<DreamModule>` + a stable `Arc<CodeLoadEpoch>` and drives via
//! `call_function_shared_with_epoch_and_bif_table`, removing both confounds.
//!
//! With that, the live seam shows the JIT a NET WIN -- roughly ~2x faster than
//! the interpreter for this workload (single-host, one run; a formal quiet-host
//! re-baseline is owed before quoting figures). Consequently the "`unsafe-jit`
//! is NOT CI-ready" conclusion below rested on confounded numbers and does not
//! stand. The historical analysis is retained below for the record of what the
//! old harness reported and the (still-correct) per-call-setup reasoning it
//! developed -- only its top-line net-loss verdict is reversed.
//!
//! ## RESULT (2026-07-01, quiet host) -- [SUPERSEDED, see above] the JIT is a NET LOSS in the live path
//!
//! 50 sequential calls to a 32-op leaf in ONE process (so the X-bank grows once
//! and the per-process setup amortises):
//!
//! ```text
//! live_50call/n32/interp  ~55 us       live_50call/n32/jit  ~131 us   (2.4x SLOWER)
//! ```
//!
//! The per-op slope said ~13x; the LIVE seam says the JIT is **2.4x slower** for
//! a 32-op leaf even AFTER the `x_regs` frame-reuse (which removed the
//! per-call 1024-Term allocation -- a real ~2x improvement that was necessary
//! but NOT sufficient). The remaining ~1.5 us/call of JIT overhead is the
//! IRREDUCIBLE-ish cost of re-entering native code per leaf call: a fresh
//! 256-slot `y_stack` + a `call_stack` Box (per call), the cache + hotness
//! HashMap lookups, the `function_at_ip` scan, and the `JitFrame`/`JitCodeCtx`
//! setup. For a 32-op leaf the JIT's native execution saving does not amortise
//! that per-CALL setup.
//!
//! **CONCLUSION (the hard, honest one): the Tier-1 leaf-JIT-via-seam is NOT a
//! net win for typical leaves, and `unsafe-jit` is NOT CI-ready.** The dispatch
//! win the v0.7 program needs is NOT reachable by JIT'ing leaves one-call-at-a-
//! time through a re-entrant seam -- the per-call setup dominates. The real win
//! requires either S3 (JIT inter-function calls so a hot function and its leaf
//! callees run as ONE native body, paying the frame setup ONCE per hot region,
//! not per leaf call) and/or S4-S6 Tier-2 (inline the leaf into the caller's
//! specialized code, no re-entry at all). Further per-call micro-opt (y_stack
//! reuse, lookup caching, scan elimination) would shave the ~1.5 us but the
//! architecture's per-leaf-call re-entry is the ceiling. THIS is why the
//! live-path A/B is the ADR-0009 gate: it reveals that the per-op speed
//! (the microbench) does not translate to a live win without S3/Tier-2.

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

/// One module with `caller/0` -> `n_calls` sequential local `Call chain/2`, and
/// `chain/2` = `n_ops` adds. Each call block is `Move 3->X0; Move 4->X1; Call
/// chain` (the seam hook point); `caller` returns the last result (3 + 4*n_ops).
///
/// `n_calls` MUST be > 1: the whole point is to call the leaf MANY times in ONE
/// process so the frame-reuse win shows -- the process X bank is grown to full
/// width on the first call and REUSED on the rest. (A single call per process
/// pays the grow every time and hides the win.)
fn caller_and_chain(
    atom_table: &AtomTable,
    plus: BifRef,
    n_calls: usize,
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
    ];
    // n_calls sequential call blocks (3 instrs each): set args, call chain.
    for _ in 0..n_calls {
        instrs.push(Instruction::Move {
            src: Operand::Literal(dreamvm_term::OffHeapTerm::detach(&Term::int(3))),
            dst: Register::X(0),
        });
        instrs.push(Instruction::Move {
            src: Operand::Literal(dreamvm_term::OffHeapTerm::detach(&Term::int(4))),
            dst: Register::X(1),
        });
        instrs.push(Instruction::Call {
            arity: 2,
            label: Label(4),
        });
    }
    instrs.push(Instruction::Return);
    // chain/2.
    instrs.push(Instruction::Label { n: 3 });
    instrs.push(Instruction::FuncInfo {
        module: modname.clone(),
        function: chain.clone(),
        arity: 2,
    });
    instrs.push(Instruction::Label { n: 4 }); // chain entry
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

    // Layout: 0:L1, 1:FI(caller), 2:L2, then 3*n_calls call-block instrs (last at
    // index `2 + 3*n_calls`), then Return (+1), L3 (+2), FI(chain) (+3), L4 /
    // chain entry (+4).
    let last_call_instr = 2 + 3 * n_calls;
    let mut offsets = LabelOffsets::new();
    offsets.insert(Label(1), 0);
    offsets.insert(Label(2), 2);
    offsets.insert(Label(3), last_call_instr + 2);
    offsets.insert(Label(4), last_call_instr + 4);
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

/// Drive one full workload through the SAME invocation path for both legs.
///
/// The interp and JIT legs must differ ONLY by whether the leaf-JIT factory is
/// registered -- not by the call entry. Both share ONE `Arc<DreamModule>` (a
/// refcount bump, not a per-call deep clone) and ONE `Arc<CodeLoadEpoch>`.
///
/// The shared epoch is the load-bearing part: `call_function` mints a FRESH
/// `CodeLoadEpoch` per call, and the thread-local leaf-JIT `JitCache` keys its
/// staleness on the epoch Arc IDENTITY (`sync_epoch`'s `Arc::ptr_eq`). A
/// per-iteration epoch therefore clears the cache and forces a full Cranelift
/// recompile on EVERY `b.iter` iteration -- turning a run-time measurement into
/// a compile-time one. A stable epoch keeps the compiled leaf warm across
/// iterations so the JIT leg measures execution, not compilation.
#[inline]
fn drive(
    module: &std::sync::Arc<DreamModule>,
    entry: &AtomIndex,
    bif_table: &std::sync::Arc<BifTable>,
    _epoch: &std::sync::Arc<dreamvm_interp::CodeLoadEpoch>,
) -> Result<Term, dreamvm_interp::InterpError> {
    #[cfg(feature = "unsafe-jit")]
    {
        dreamvm_interp::call_function_shared_with_epoch_and_bif_table(
            std::sync::Arc::clone(module),
            entry.clone(),
            black_box(&[]),
            bif_table,
            std::sync::Arc::clone(_epoch),
        )
    }
    #[cfg(not(feature = "unsafe-jit"))]
    {
        dreamvm_interp::call_function_shared(
            std::sync::Arc::clone(module),
            entry.clone(),
            black_box(&[]),
            bif_table,
        )
    }
}

fn bench_live(c: &mut Criterion) {
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let plus = plus_bif_ref(&atom_table, &bif_table);

    // 50 sequential calls to a 32-op leaf in ONE process: the X bank grows once
    // and is reused on the other 49 (the frame-reuse win), and the per-process
    // setup amortises so the ratio reflects per-CALL cost.
    let n_calls = 50usize;
    let n_ops = 32usize;
    let (module, caller) = caller_and_chain(&atom_table, plus, n_calls, n_ops);
    let expected = Term::int(3 + 4 * n_ops as i64); // caller returns the last call's result

    // Share the module + BIF table + code-load epoch across iterations (see
    // `drive`): the JIT cache stays warm instead of recompiling every iteration.
    let module = std::sync::Arc::new(module);
    let bif_table = std::sync::Arc::new(bif_table);
    let epoch = std::sync::Arc::new(dreamvm_interp::CodeLoadEpoch::new());

    // INTERP leg FIRST -- no factory registered, so the op_call seam is a no-op.
    c.bench_function("live_50call/n32/interp", |b| {
        b.iter(|| {
            let r = drive(&module, &caller, &bif_table, &epoch);
            debug_assert_eq!(r.unwrap(), expected);
        });
    });

    // Install the real Cranelift hook (process-wide, permanent).
    #[cfg(feature = "unsafe-jit")]
    dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);

    // JIT leg -- the seam now routes chain/2 through Cranelift (criterion's
    // warm-up runs past the hotness threshold, so the measured phase is JIT'd).
    c.bench_function("live_50call/n32/jit", |b| {
        b.iter(|| {
            let r = drive(&module, &caller, &bif_table, &epoch);
            debug_assert_eq!(r.unwrap(), expected);
        });
    });
}

criterion_group!(benches, bench_live);
criterion_main!(benches);
