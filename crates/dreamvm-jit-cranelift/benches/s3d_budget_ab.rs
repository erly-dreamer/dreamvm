//! S3d native-call vs the BUDGET-BUMP stopgap, swept by HEAD SIZE.
//!
//! The honest question the kill criterion hinges on (per the lead): is there a
//! REALISTIC hot-head size where inlining N copies (the "just raise
//! `S3_INLINE_BUDGET`" stopgap) blows code size / i-cache, so the native call
//! (1 compiled copy + N cheap calls) wins? A TINY head always favors inline (no
//! call cost, no code blowup) -- which is why the earlier `s3d_region` null used
//! the wrong regime. Here the head is a REAL arithmetic body of `M` ops, M swept.
//!
//! Shape: `driver/0` (interp) -> op_call `outer/0` (one seam entry) -> N=50 x
//! `Call head/0`. `head/0` is `M` `GcBif2` adds (self-contained, no leaf), so its
//! size scales with M. Two JIT lowerings of the SAME module, selected by env so
//! the A/B needs no recompile:
//!   NATIVE (default env):            outer native-calls head (1 head copy + 50 calls)
//!   INLINE (DREAM_JIT_FORCE_INLINE=1 outer inlines head 50x (50 copies -> code blowup
//!           DREAM_JIT_BUDGET=big):    at large M)
//!
//! Run BOTH and compare the `jit` numbers per M:
//!   cargo bench -p dreamvm-jit-cranelift --bench s3d_budget_ab --features unsafe-jit
//!   DREAM_JIT_FORCE_INLINE=1 DREAM_JIT_BUDGET=2000000 \
//!     cargo bench -p dreamvm-jit-cranelift --bench s3d_budget_ab --features unsafe-jit
//!
//! Verdict: if INLINE >= NATIVE at every realistic M (within noise), native-call
//! adds nothing the budget-bump doesn't -> S3d-as-perf-lever is a null, bank
//! "S3a+reuse + raised budget". If NATIVE clearly beats INLINE at large M, S3d
//! earns its place.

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

/// `driver/0 -> outer/0 -> head/0 (xN)`; head is `M` adds. Labels 1/2 driver,
/// 3/4 outer, 5/6 head.
fn driver_outer_head(
    atom_table: &AtomTable,
    plus: BifRef,
    n_head_calls: usize,
    head_ops: usize,
) -> (DreamModule, AtomIndex) {
    let modname = atom_table.intern("s3dab").expect("intern module");
    let driver = atom_table.intern("driver").expect("intern driver");
    let outer = atom_table.intern("outer").expect("intern outer");
    let head = atom_table.intern("head").expect("intern head");

    let mut instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: modname.clone(),
            function: driver.clone(),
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
            function: outer.clone(),
            arity: 0,
        },
        Instruction::Label { n: 4 }, // outer entry
    ];
    for _ in 0..n_head_calls {
        instrs.push(Instruction::Call {
            arity: 0,
            label: Label(6),
        });
    }
    instrs.push(Instruction::Return);

    // head/0: X0=3, X1=4, then head_ops adds (X0 = X0 + X1). Result = 3 + 4*ops.
    instrs.push(Instruction::Label { n: 5 });
    instrs.push(Instruction::FuncInfo {
        module: modname.clone(),
        function: head.clone(),
        arity: 0,
    });
    instrs.push(Instruction::Label { n: 6 }); // head entry
    instrs.push(Instruction::Move {
        src: Operand::Literal(dreamvm_term::OffHeapTerm::detach(&Term::int(3))),
        dst: Register::X(0),
    });
    instrs.push(Instruction::Move {
        src: Operand::Literal(dreamvm_term::OffHeapTerm::detach(&Term::int(4))),
        dst: Register::X(1),
    });
    for _ in 0..head_ops {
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
    for (i, ins) in instrs.iter().enumerate() {
        if let Instruction::Label { n } = ins {
            offsets.insert(Label(*n), i);
        }
    }
    let module = DreamModule::with_defaults(
        modname,
        vec![
            FunctionIr {
                name: driver.clone(),
                arity: 0,
                entry: Label(2),
            },
            FunctionIr {
                name: outer,
                arity: 0,
                entry: Label(4),
            },
            FunctionIr {
                name: head,
                arity: 0,
                entry: Label(6),
            },
        ],
        instrs,
        offsets,
    );
    (module, driver)
}

#[cfg(feature = "unsafe-jit")]
fn assert_outer_compiles(module: &DreamModule, atom_table: &AtomTable, bif: &BifTable) {
    use dreamvm_jit_cranelift::{JitCache, JitCompiler};
    let outer = atom_table.intern("outer").expect("intern outer");
    let mut cache = JitCache::new();
    let mut compiler =
        JitCompiler::new(std::sync::Arc::new(BifTable::new())).expect("create JitCompiler");
    let _ = dreamvm_jit_cranelift::run_or_interpret(
        &mut cache,
        &mut compiler,
        module,
        outer.clone(),
        0,
        &[],
        bif,
    );
    assert!(
        cache.get_compiled(&module.name, &outer, 0).is_some(),
        "outer/0 must compile (native-call or inline depending on env) -- else the \
         JIT leg is not measuring what it claims"
    );
}

/// Drive one full workload through the SAME invocation path for both legs.
///
/// The interp and JIT legs must differ ONLY by whether the leaf-JIT factory is
/// registered -- not by the call entry. Both share one `Arc<DreamModule>` (a
/// refcount bump, not a per-call deep clone) and a PER-MODULE `Arc<CodeLoadEpoch>`.
///
/// The shared epoch is load-bearing: `call_function` mints a FRESH
/// `CodeLoadEpoch` per call, and the thread-local leaf-JIT `JitCache` keys its
/// staleness on the epoch Arc IDENTITY (`sync_epoch`'s `Arc::ptr_eq`). A
/// per-iteration epoch clears the cache and forces a full Cranelift recompile on
/// EVERY `b.iter` iteration -- measuring compile time, not run time. A stable
/// epoch keeps the compiled region warm.
///
/// PER-MODULE (not one global) epoch is required for correctness: every M module
/// reuses the SAME module atom `s3dab` and the SAME cache key `(s3dab, outer, 0)`
/// for a DIFFERENT body. A distinct epoch per M clears the cache when the bench
/// moves from one M leg to the next, so each M compiles and measures its OWN
/// body; within an M leg the epoch is stable so the cache stays warm.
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

fn bench_s3d_budget(c: &mut Criterion) {
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let plus = plus_bif_ref(&atom_table, &bif_table);

    let n_head_calls = 50usize;
    let head_sizes = [4usize, 16, 64, 256];
    // Label the JIT leg by the env-selected lowering so the two runs are
    // unambiguous in the report.
    let mode = if std::env::var_os("DREAM_JIT_FORCE_INLINE").is_some() {
        "inline"
    } else {
        "native"
    };

    // One module per M, each with its OWN stable epoch (see `drive`).
    let bif_table = std::sync::Arc::new(bif_table);
    let modules: Vec<(
        usize,
        std::sync::Arc<DreamModule>,
        AtomIndex,
        std::sync::Arc<dreamvm_interp::CodeLoadEpoch>,
    )> = head_sizes
        .iter()
        .map(|&m| {
            let t = AtomTable::default();
            let (module, driver) = driver_outer_head(&t, plus, n_head_calls, m);
            (
                m,
                std::sync::Arc::new(module),
                driver,
                std::sync::Arc::new(dreamvm_interp::CodeLoadEpoch::new()),
            )
        })
        .collect();

    for (m, module, driver, epoch) in &modules {
        let expected = Term::int(3 + 4 * *m as i64);
        c.bench_function(&format!("s3dab/M{m}/interp"), |b| {
            b.iter(|| {
                let r = drive(module, driver, &bif_table, epoch);
                debug_assert_eq!(r.unwrap(), expected);
            });
        });
    }

    #[cfg(feature = "unsafe-jit")]
    dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);

    for (m, module, driver, epoch) in &modules {
        #[cfg(feature = "unsafe-jit")]
        assert_outer_compiles(module, &atom_table, &bif_table);
        let expected = Term::int(3 + 4 * *m as i64);
        c.bench_function(&format!("s3dab/M{m}/jit-{mode}"), |b| {
            b.iter(|| {
                let r = drive(module, driver, &bif_table, epoch);
                debug_assert_eq!(r.unwrap(), expected);
            });
        });
    }
}

criterion_group!(benches, bench_s3d_budget);
criterion_main!(benches);
