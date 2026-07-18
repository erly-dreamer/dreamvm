//! S3a inter-function inlining A/B: a hot head calling K leaf helpers, measured
//! REGION-vs-INTERP with K swept. This is the ADR-0009 gate for S3a.
//!
//! ## What this measures (and why the shape is what it is)
//!
//! [[live_jit]] showed the Tier-1 leaf-JIT-via-seam is a NET LOSS (~2.4x slower)
//! because each leaf call pays ~1.5us of native re-entry setup. S3a's thesis is
//! that folding a hot head AND its leaf callees into ONE native region pays that
//! setup ONCE per region entry instead of once per leaf call, so the win scales
//! with K = the number of leaf calls folded in.
//!
//! The workload is a THREE-level structure so the head itself is JIT'd through
//! the seam:
//!   driver/0  -- N sequential `op_call head/0` (top-level interp, never JIT'd)
//!   head/0    -- K sequential `op_call leaf/2` then Return (the S3a REGION)
//!   leaf/2    -- a small multi-op arithmetic leaf (n_ops adds)
//!
//! `driver/0` runs in `call_function` (top-level) so it stays interpreted in
//! BOTH legs; only `head/0`'s execution differs. In the interp leg (no factory)
//! head + all K leaves are interpreted per driver call. In the JIT leg (factory
//! registered) head goes hot and S3a compiles it with all K leaves INLINED, so
//! one driver call makes N region entries instead of N*(head + K leaf calls).
//!
//! ## Honest success condition (per the design doc, section 7)
//!
//! S3a should clear ADR-0009's >=20% region-vs-interp for a realistic K (>=3-4).
//! At K=1 it degenerates to a single-leaf Tier-1 region (~1x, the known net-loss
//! regime) -- that is EXPECTED, not a failure. If it does NOT clear 20% at
//! realistic K, that null result is itself the deliverable (it re-sequences
//! toward S3d, folding the head's own caller in). Read the K-slope, not one K.
//!
//! Run with:
//!   cargo bench -p dreamvm-jit-cranelift --bench s3a_region --features unsafe-jit
//!
//! Without `unsafe-jit` the seam is compiled out (both legs interp, ~1x); only
//! the feature build is meaningful.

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

/// Lift the `erlang:'+'/2` `BifRef` out of `arith:add/2`'s `GcBif2` (so the leaf
/// does real arithmetic without hand-constructing a BifRef).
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

/// Build a module with `driver/0` -> `n_calls` sequential `Call head/0`, and
/// `head/0` -> `k` sequential `Call leaf/2`, and `leaf/2` = `n_ops` adds.
///
/// Layout (labels): 1/2 driver, 3/4 head, 5/6 leaf. Offsets are computed by
/// scanning the flat stream (the loader's own discipline).
fn driver_head_leaf(
    atom_table: &AtomTable,
    plus: BifRef,
    n_calls: usize,
    k: usize,
    n_ops: usize,
) -> (DreamModule, AtomIndex) {
    let modname = atom_table.intern("s3amod").expect("intern module");
    let driver = atom_table.intern("driver").expect("intern driver");
    let head = atom_table.intern("head").expect("intern head");
    let leaf = atom_table.intern("leaf").expect("intern leaf");

    let mut instrs = vec![
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: modname.clone(),
            function: driver.clone(),
            arity: 0,
        },
        Instruction::Label { n: 2 }, // driver entry
    ];
    for _ in 0..n_calls {
        instrs.push(Instruction::Call {
            arity: 0,
            label: Label(4), // head/0 entry
        });
    }
    instrs.push(Instruction::Return);

    // head/0: K blocks of (set args, call leaf/2); return last result.
    instrs.push(Instruction::Label { n: 3 });
    instrs.push(Instruction::FuncInfo {
        module: modname.clone(),
        function: head.clone(),
        arity: 0,
    });
    instrs.push(Instruction::Label { n: 4 }); // head entry
    for _ in 0..k {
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
            label: Label(6), // leaf/2 entry
        });
    }
    instrs.push(Instruction::Return);

    // leaf/2: n_ops adds (X0 = X0 + X1), returning 3 + 4*n_ops.
    instrs.push(Instruction::Label { n: 5 });
    instrs.push(Instruction::FuncInfo {
        module: modname.clone(),
        function: leaf.clone(),
        arity: 2,
    });
    instrs.push(Instruction::Label { n: 6 }); // leaf entry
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
                name: head,
                arity: 0,
                entry: Label(4),
            },
            FunctionIr {
                name: leaf,
                arity: 2,
                entry: Label(6),
            },
        ],
        instrs,
        offsets,
    );
    (module, driver)
}

/// Fail loudly if `head/0` does NOT compile under S3a: otherwise the JIT leg
/// would silently measure interp-vs-interp and the whole A/B would be a lie.
#[cfg(feature = "unsafe-jit")]
fn assert_head_compiles(module: &DreamModule, atom_table: &AtomTable, bif_table: &BifTable) {
    use dreamvm_jit_cranelift::{JitCache, JitCompiler};
    let head = atom_table.intern("head").expect("intern head");
    let mut cache = JitCache::new();
    let mut compiler =
        JitCompiler::new(std::sync::Arc::new(BifTable::new())).expect("create JitCompiler");
    // run_or_interpret compiles on first call; then check the cache.
    let _ = dreamvm_jit_cranelift::run_or_interpret(
        &mut cache,
        &mut compiler,
        module,
        head.clone(),
        0,
        &[],
        bif_table,
    );
    assert!(
        cache.get_compiled(&module.name, &head, 0).is_some(),
        "S3a must compile head/0 into a region -- else the JIT leg is not measuring inlining"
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
/// PER-MODULE (not one global) epoch is required for correctness: every K module
/// reuses the SAME module atom `s3amod` and the SAME cache key `(s3amod, head, 0)`
/// for a DIFFERENT head body. A distinct epoch per K clears the cache when the
/// bench moves from one K leg to the next (Arc identity changes), so each K
/// compiles and measures its OWN body; within a K leg the epoch is stable so the
/// cache stays warm.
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

fn bench_s3a(c: &mut Criterion) {
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let plus = plus_bif_ref(&atom_table, &bif_table);

    let n_calls = 50usize; // >> the hotness threshold, so head is JIT'd in-measure
    let n_ops = 4usize; // a small realistic leaf body
    let ks = [1usize, 2, 4, 8];

    // Build one module per K, each with its OWN stable epoch (see `drive`).
    // Distinct atom tables would give distinct module atoms, but sharing is fine:
    // each K rebuilds the SAME module atom `s3amod` with a different head body;
    // the per-K modules are independent values, kept distinct in the cache by the
    // per-module epoch.
    let bif_table = std::sync::Arc::new(bif_table);
    let modules: Vec<(
        usize,
        std::sync::Arc<DreamModule>,
        AtomIndex,
        std::sync::Arc<dreamvm_interp::CodeLoadEpoch>,
    )> = ks
        .iter()
        .map(|&k| {
            let t = AtomTable::default();
            let (m, driver) = driver_head_leaf(&t, plus, n_calls, k, n_ops);
            (
                k,
                std::sync::Arc::new(m),
                driver,
                std::sync::Arc::new(dreamvm_interp::CodeLoadEpoch::new()),
            )
        })
        .collect();

    // INTERP legs FIRST -- no factory registered, so the op_call seam is a no-op.
    for (k, module, driver, epoch) in &modules {
        let expected = Term::int(3 + 4 * n_ops as i64);
        c.bench_function(&format!("s3a/K{k}/interp"), |b| {
            b.iter(|| {
                let r = drive(module, driver, &bif_table, epoch);
                debug_assert_eq!(r.unwrap(), expected);
            });
        });
    }

    // Install the real Cranelift hook (process-wide, permanent).
    #[cfg(feature = "unsafe-jit")]
    dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);

    // JIT legs -- the seam now routes head/0 through Cranelift as an S3a region.
    for (k, module, driver, epoch) in &modules {
        #[cfg(feature = "unsafe-jit")]
        assert_head_compiles(module, &atom_table, &bif_table);
        let expected = Term::int(3 + 4 * n_ops as i64);
        c.bench_function(&format!("s3a/K{k}/jit"), |b| {
            b.iter(|| {
                let r = drive(module, driver, &bif_table, epoch);
                debug_assert_eq!(r.unwrap(), expected);
            });
        });
    }
}

criterion_group!(benches, bench_s3a);
criterion_main!(benches);
