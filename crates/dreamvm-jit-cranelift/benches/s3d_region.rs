//! S3d caller-fold A/B: a JIT'd OUTER native-calls the HEAD, so the ~1.1us seam
//! entry is paid ONCE (at outer) instead of once per head call. This is the K=1
//! rescue -- the regime S3a+reuse left at 1.35x SLOWER.
//!
//! ## Shape (four levels, so the head is reached by a NATIVE call, not the seam)
//!   driver/0  -- interp top (`call_function`); ONE `op_call outer/0` (the sole
//!                seam entry, JIT'd after warmup)
//!   outer/0   -- N sequential `Call head/0`; called >=2x -> head is NATIVE-called
//!   head/0    -- K sequential `Call leaf/2` (the S3a region; K=1 inlines the leaf)
//!   leaf/2    -- a small multi-op arithmetic leaf (n_ops adds)
//!
//! In the JIT leg the seam fires ONCE for outer; outer's N calls to head are
//! native (~ns each), and head's K leaf calls are inlined (K=1) or native (K>=2).
//! Compare to the interp leg (no factory): driver->outer->head(xN)->leaf(xK) all
//! interpreted. The delta isolates the caller-fold: paying the seam entry once
//! vs once per head call (the S3a ceiling).
//!
//! ## Honest read
//! The headline is K=1: S3a+reuse was 1.35x SLOWER there (the head was a per-call
//! seam entry). S3d should bring K=1 to >= interp parity, ideally clearing 20%.
//! If it does NOT, the "raise S3_INLINE_BUDGET for repeated heads" stopgap is the
//! valid finding -- report it, don't force a win.
//!
//! Run:
//!   cargo bench -p dreamvm-jit-cranelift --bench s3d_region --features unsafe-jit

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

/// Build `driver/0 -> outer/0 -> head/0 (xN native) -> leaf/2 (xK)`.
/// Labels: 1/2 driver, 3/4 outer, 5/6 head, 7/8 leaf.
fn driver_outer_head_leaf(
    atom_table: &AtomTable,
    plus: BifRef,
    n_head_calls: usize,
    k: usize,
    n_ops: usize,
) -> (DreamModule, AtomIndex) {
    let modname = atom_table.intern("s3dmod").expect("intern module");
    let driver = atom_table.intern("driver").expect("intern driver");
    let outer = atom_table.intern("outer").expect("intern outer");
    let head = atom_table.intern("head").expect("intern head");
    let leaf = atom_table.intern("leaf").expect("intern leaf");

    let mut instrs = vec![
        // driver/0: one op_call to outer (the sole seam entry).
        Instruction::Label { n: 1 },
        Instruction::FuncInfo {
            module: modname.clone(),
            function: driver.clone(),
            arity: 0,
        },
        Instruction::Label { n: 2 }, // driver entry
        Instruction::Call {
            arity: 0,
            label: Label(4), // outer/0
        },
        Instruction::Return,
        // outer/0: N sequential Call head/0 (>=2 -> head is native-called).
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
            label: Label(6), // head/0
        });
    }
    instrs.push(Instruction::Return);

    // head/0: K blocks of (set args, call leaf/2); return last.
    instrs.push(Instruction::Label { n: 5 });
    instrs.push(Instruction::FuncInfo {
        module: modname.clone(),
        function: head.clone(),
        arity: 0,
    });
    instrs.push(Instruction::Label { n: 6 }); // head entry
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
            label: Label(8), // leaf/2
        });
    }
    instrs.push(Instruction::Return);

    // leaf/2: n_ops adds.
    instrs.push(Instruction::Label { n: 7 });
    instrs.push(Instruction::FuncInfo {
        module: modname.clone(),
        function: leaf.clone(),
        arity: 2,
    });
    instrs.push(Instruction::Label { n: 8 }); // leaf entry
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
                name: outer,
                arity: 0,
                entry: Label(4),
            },
            FunctionIr {
                name: head,
                arity: 0,
                entry: Label(6),
            },
            FunctionIr {
                name: leaf,
                arity: 2,
                entry: Label(8),
            },
        ],
        instrs,
        offsets,
    );
    (module, driver)
}

/// Fail loudly if `outer/0` does NOT compile AND native-call `head/0`; otherwise
/// the JIT leg is not measuring the caller-fold.
#[cfg(feature = "unsafe-jit")]
fn assert_outer_native_calls_head(module: &DreamModule, atom_table: &AtomTable, bif: &BifTable) {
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
        "S3d must compile outer/0 (which native-calls head/0) -- else the JIT leg \
         is not measuring the caller-fold"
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
/// reuses the SAME module atom `s3dmod` and the SAME cache key `(s3dmod, outer, 0)`
/// for a DIFFERENT body. A distinct epoch per K clears the cache when the bench
/// moves from one K leg to the next, so each K compiles and measures its OWN
/// body; within a K leg the epoch is stable so the cache stays warm.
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

fn bench_s3d(c: &mut Criterion) {
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let plus = plus_bif_ref(&atom_table, &bif_table);

    let n_head_calls = 50usize;
    let n_ops = 4usize;
    let ks = [1usize, 2, 4, 8];

    // One module per K, each with its OWN stable epoch (see `drive`).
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
            let (m, driver) = driver_outer_head_leaf(&t, plus, n_head_calls, k, n_ops);
            (
                k,
                std::sync::Arc::new(m),
                driver,
                std::sync::Arc::new(dreamvm_interp::CodeLoadEpoch::new()),
            )
        })
        .collect();

    // INTERP legs FIRST (no factory registered -> op_call seam is a no-op).
    for (k, module, driver, epoch) in &modules {
        let expected = Term::int(3 + 4 * n_ops as i64);
        c.bench_function(&format!("s3d/K{k}/interp"), |b| {
            b.iter(|| {
                let r = drive(module, driver, &bif_table, epoch);
                debug_assert_eq!(r.unwrap(), expected);
            });
        });
    }

    // Install the Cranelift hook (process-wide, permanent).
    #[cfg(feature = "unsafe-jit")]
    dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);

    // JIT legs: the seam JITs outer/0, which native-calls head/0.
    for (k, module, driver, epoch) in &modules {
        #[cfg(feature = "unsafe-jit")]
        assert_outer_native_calls_head(module, &atom_table, &bif_table);
        let expected = Term::int(3 + 4 * n_ops as i64);
        c.bench_function(&format!("s3d/K{k}/jit"), |b| {
            b.iter(|| {
                let r = drive(module, driver, &bif_table, epoch);
                debug_assert_eq!(r.unwrap(), expected);
            });
        });
    }
}

criterion_group!(benches, bench_s3d);
criterion_main!(benches);
