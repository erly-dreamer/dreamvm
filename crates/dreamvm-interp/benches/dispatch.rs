// Criterion benchmarks for the dreamvm-interp dispatch loop.
//
// Workload: `factorial(20)` and `factorial(5)` end-to-end via
// `call_function_with_policy::<LatencyPolicy>`. These exercise the full
// dispatch loop including:
//   - IR instruction fetch and decode
//   - Arithmetic BIF dispatch (erlang:*/2, erlang:-/2, erlang:=</2, erlang:=:=/2)
//   - Call / Return frame push and pop
//   - Reduction accounting
//
// The factorial fixture is compiled from `.erl` source against the mise-pinned OTP
// and committed under `dreamvm-test-fixtures`. Loading and lowering happen outside
// the timed region; each iteration exercises only the dispatch loop.
//
// Performance budget (from `docs/crates/dreamvm-interp.md`):
//   factorial(20) round-trip: O(10 us) target at v0.2 baseline.
//   B3 (bif-macro rewrite) must not regress this by more than 5%.
//   v0.3+ comparisons should exceed the v0.2 baseline after any unsafe-arena work.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_interp::{LatencyPolicy, call_function_with_policy};
use dreamvm_ir::{
    AtomLowerer, DreamModule, FunctionIr, Instruction, Label, LabelOffsets, Operand, Register,
    lower,
};
use dreamvm_loader::parse_beam;
use dreamvm_term::{AtomIndex, OffHeapTerm, ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Setup helpers (outside the timed region)
// ---------------------------------------------------------------------------

struct AtomTableLowerer<'a>(&'a AtomTable);

impl<'a> AtomLowerer for AtomTableLowerer<'a> {
    fn lower_atom(&self, atom: &Atom) -> AtomIndex {
        self.0
            .intern(atom.as_str())
            .expect("atom table cap exceeded in bench setup")
    }
}

struct BenchFixture {
    module: DreamModule,
    bif_table: BifTable,
    fact_atom: AtomIndex,
}

impl BenchFixture {
    fn new() -> Self {
        let atom_table = AtomTable::default();
        let bif_table = BifTable::new();
        let bytes = dreamvm_test_fixtures::fixture_bytes("factorial");
        let module_repr = parse_beam(bytes).expect("parse_beam must succeed");
        let lowerer = AtomTableLowerer(&atom_table);
        let module = lower(&module_repr, &lowerer, &bif_table).expect("lower must succeed");
        let fact_atom = atom_table.intern("fact").expect("intern must succeed");
        Self {
            module,
            bif_table,
            fact_atom,
        }
    }
}

/// A single-module fixture loaded from raw `.beam` bytes, exposing one entry
/// function by atom. Shared shape for the `fib` and `list_walk` dispatch-loop
/// micro-benchmarks (no cross-module calls; the whole workload stays inside the
/// dispatch loop).
struct ModuleFixture {
    module: DreamModule,
    bif_table: BifTable,
    entry_atom: AtomIndex,
}

impl ModuleFixture {
    fn from_bytes(bytes: &[u8], entry: &str) -> Self {
        let atom_table = AtomTable::default();
        let bif_table = BifTable::new();
        let module_repr = parse_beam(bytes).expect("parse_beam must succeed");
        let lowerer = AtomTableLowerer(&atom_table);
        let module = lower(&module_repr, &lowerer, &bif_table).expect("lower must succeed");
        let entry_atom = atom_table.intern(entry).expect("intern entry must succeed");
        Self {
            module,
            bif_table,
            entry_atom,
        }
    }
}

// ---------------------------------------------------------------------------
// Benchmark: factorial(20) and factorial(5) end-to-end dispatch
// ---------------------------------------------------------------------------

fn bench_interp(c: &mut Criterion) {
    let fixture = BenchFixture::new();

    let mut group = c.benchmark_group("interp");

    // factorial(20): exercises deep recursion; primary ADR 0009 data point.
    let arg20 = Term::from(20_i64);
    group.bench_function("factorial20/latency_policy", |b| {
        b.iter_batched(
            || fixture.fact_atom.clone(),
            |atom| {
                let result = call_function_with_policy::<LatencyPolicy>(
                    black_box(&fixture.module),
                    atom,
                    black_box(std::slice::from_ref(&arg20)),
                    &fixture.bif_table,
                )
                .expect("factorial(20) must not fail");
                black_box(result);
            },
            BatchSize::SmallInput,
        );
    });

    // factorial(5): smaller recursion depth; isolates base overhead.
    let arg5 = Term::from(5_i64);
    group.bench_function("factorial5/latency_policy", |b| {
        b.iter_batched(
            || fixture.fact_atom.clone(),
            |atom| {
                let result = call_function_with_policy::<LatencyPolicy>(
                    black_box(&fixture.module),
                    atom,
                    black_box(std::slice::from_ref(&arg5)),
                    &fixture.bif_table,
                )
                .expect("factorial(5) must not fail");
                black_box(result);
            },
            BatchSize::SmallInput,
        );
    });

    group.finish();
}

// ---------------------------------------------------------------------------
// Benchmark: fib(28) -- pure call / recursion + small-int arith + guards
// ---------------------------------------------------------------------------
//
// `fib(N)` (naive double recursion) is the canonical fixnum call-stress: no
// bignum confound, exponential call volume. It exercises the call/return path,
// the `is_integer` + `is_ge` (`N > 1`) read-only guards, the `select_val` /
// clause-head dispatch, and the small-integer arith fast path -- the opcodes
// the per-opcode clone-elimination lever touches on the recursion spine. The
// fixture is module-local (no cross-module calls), so the whole workload lives
// in the dispatch loop.
fn bench_fib(c: &mut Criterion) {
    let fixture = ModuleFixture::from_bytes(dreamvm_test_fixtures::fixture_bytes("fib"), "fib");

    let mut group = c.benchmark_group("fib");
    let arg = Term::from(28_i64);
    group.bench_function("fib28/latency_policy", |b| {
        b.iter_batched(
            || fixture.entry_atom.clone(),
            |atom| {
                let result = call_function_with_policy::<LatencyPolicy>(
                    black_box(&fixture.module),
                    atom,
                    black_box(std::slice::from_ref(&arg)),
                    &fixture.bif_table,
                )
                .expect("fib(28) must not fail");
                black_box(result);
            },
            BatchSize::SmallInput,
        );
    });
    group.finish();
}

// ---------------------------------------------------------------------------
// Benchmark: list_walk -- cons destructure (get_list) + list guards
// ---------------------------------------------------------------------------
//
// `list_walk:sum_built(N)` builds an N-element list (put_list) then folds it to
// an integer, recursing one cons-cell per step. This is the LIST-HEAVY dispatch
// workload: each fold step fires `is_nonempty_list` / `is_nil` (head match),
// `get_list` (cons destructure), `is_integer` (element guard), and small-int
// arith -- exactly the read-only-guard + element-extract opcodes the clone
// lever targets. Under the default collector a cons clone is an O(spine)
// rebuild, so the get_list whole-cons clone the lever removed was the dominant
// per-step cost. The fixture is self-contained (no external module deps).
// `list_walk.erl` is committed next to this bench; regenerate the `.beam` with
// the mise-pinned erlc: `erlc -o crates/dreamvm-interp/benches \
// crates/dreamvm-interp/benches/list_walk.erl`.
fn bench_list_walk(c: &mut Criterion) {
    const LIST_WALK_BEAM: &[u8] = include_bytes!("list_walk.beam");
    let fixture = ModuleFixture::from_bytes(LIST_WALK_BEAM, "sum_built");

    let mut group = c.benchmark_group("list_walk");
    let arg = Term::from(2000_i64);
    group.bench_function("sum_built2000/latency_policy", |b| {
        b.iter_batched(
            || fixture.entry_atom.clone(),
            |atom| {
                let result = call_function_with_policy::<LatencyPolicy>(
                    black_box(&fixture.module),
                    atom,
                    black_box(std::slice::from_ref(&arg)),
                    &fixture.bif_table,
                )
                .expect("list_walk:sum_built(2000) must not fail");
                black_box(result);
            },
            BatchSize::SmallInput,
        );
    });
    group.finish();
}

// ---------------------------------------------------------------------------
// Benchmark: select_val with a large case list
// ---------------------------------------------------------------------------
//
// OTP uses specialized switch machinery for large `select_val` tables. DREAM's
// interpreter currently linearly scans the `(Term, Label)` vector. This
// synthetic module keeps the dispatch loop in one scheduler slot while running
// 1000 identical 64-case selections, making the case-table lookup cost visible
// above `call_function_with_policy` setup.

const SELECT_VAL_CASES: usize = 64;
const SELECT_VAL_REPETITIONS: usize = 1000;

struct SelectValFixture {
    module: DreamModule,
    bif_table: BifTable,
    entry_atom: AtomIndex,
}

impl SelectValFixture {
    fn new(value: i64) -> Self {
        let atom_table = AtomTable::default();
        let module_name = atom_table.intern("select_val_big").expect("intern module");
        let entry_atom = atom_table.intern("run").expect("intern function");
        let entry_label = Label(1);

        let mut instructions = Vec::with_capacity(2 + SELECT_VAL_REPETITIONS.saturating_mul(2) + 1);
        let mut label_offsets = LabelOffsets::new();
        label_offsets.insert(entry_label, 0);
        instructions.push(Instruction::Label { n: entry_label.0 });
        instructions.push(Instruction::Move {
            src: Operand::Literal(dreamvm_term::OffHeapTerm::detach(&Term::from(value))),
            dst: Register::X(0),
        });

        for i in 0..SELECT_VAL_REPETITIONS {
            let after = Label(2 + i as u32);
            let cases = (0..SELECT_VAL_CASES)
                .map(|case| (OffHeapTerm::detach(&Term::from(case as i64)), after))
                .collect();
            instructions.push(Instruction::SelectVal {
                src: Operand::Register(Register::X(0)),
                fail: after,
                cases,
            });
            label_offsets.insert(after, instructions.len());
            instructions.push(Instruction::Label { n: after.0 });
        }

        instructions.push(Instruction::Return);

        let functions = vec![FunctionIr {
            name: entry_atom.clone(),
            arity: 0,
            entry: entry_label,
        }];
        let module =
            DreamModule::with_defaults(module_name, functions, instructions, label_offsets);

        Self {
            module,
            bif_table: BifTable::new(),
            entry_atom,
        }
    }
}

fn bench_select_val(c: &mut Criterion) {
    let hit_last = SelectValFixture::new((SELECT_VAL_CASES - 1) as i64);
    let miss = SelectValFixture::new(-1);

    let mut group = c.benchmark_group("select_val_64_cases");

    group.bench_function("hit_last_x1000/latency_policy", |b| {
        b.iter_batched(
            || hit_last.entry_atom.clone(),
            |atom| {
                let result = call_function_with_policy::<LatencyPolicy>(
                    black_box(&hit_last.module),
                    atom,
                    black_box(&[]),
                    &hit_last.bif_table,
                )
                .expect("select_val hit workload must not fail");
                black_box(result);
            },
            BatchSize::SmallInput,
        );
    });

    group.bench_function("miss_x1000/latency_policy", |b| {
        b.iter_batched(
            || miss.entry_atom.clone(),
            |atom| {
                let result = call_function_with_policy::<LatencyPolicy>(
                    black_box(&miss.module),
                    atom,
                    black_box(&[]),
                    &miss.bif_table,
                )
                .expect("select_val miss workload must not fail");
                black_box(result);
            },
            BatchSize::SmallInput,
        );
    });

    group.finish();
}

// ---------------------------------------------------------------------------
// Benchmark: cross-module call resolution -- O(n) scan vs O(1) cache
// ---------------------------------------------------------------------------
//
// Every cross-module call (`call_ext`, `call_ext_only`, `apply`, `apply_last`)
// resolves a target `(name, arity)` to its entry instruction offset. The old
// path did `functions.iter().find(...)` then `label_offsets.get(...)` -- O(n)
// over the module's function list on EVERY call into the module. A module-load
// / cross-module-call storm (rebar3, Elixir/iex boot) makes that scan the
// dominant per-call cost on large OTP stdlib modules (gen_server, supervisor,
// code_server: dozens to ~200 functions).
//
// `DreamModule::resolve_function` replaces the scan with a lazily-built
// `(name, arity) -> entry_ip` cache (O(1) per call after the first). This
// bench measures the per-call resolution cost on a 200-function module --
// representative of a large stdlib module -- resolving the LAST function (the
// scan's worst case; its average over uniform targets is N/2). Behaviour is
// identical; only the per-call cost changes.

const RESOLVE_MODULE_FUNCS: u32 = 200;

struct ResolveFixture {
    module: DreamModule,
    target_name: AtomIndex,
    target_arity: u32,
}

impl ResolveFixture {
    fn new() -> Self {
        let atom_table = AtomTable::default();
        let mod_name = atom_table.intern("big_module").expect("intern module");

        let mut functions = Vec::with_capacity(RESOLVE_MODULE_FUNCS as usize);
        let mut label_offsets = LabelOffsets::new();
        for i in 0..RESOLVE_MODULE_FUNCS {
            let name = atom_table
                .intern(&format!("fun_{i}"))
                .expect("intern function name");
            // Label numbering starts at 1 (0 is NO_FAIL); offset is arbitrary
            // but distinct so resolution returns a stable, unique entry_ip.
            let label = Label(i + 1);
            label_offsets.insert(label, i as usize);
            functions.push(FunctionIr {
                name,
                arity: 1,
                entry: label,
            });
        }

        // The LAST function: worst case for the linear scan.
        let target_name = atom_table
            .intern(&format!("fun_{}", RESOLVE_MODULE_FUNCS - 1))
            .expect("intern target");
        let module = DreamModule::with_defaults(
            mod_name,
            functions,
            vec![], // no instruction body needed; resolution reads functions + label_offsets
            label_offsets,
        );
        Self {
            module,
            target_name,
            target_arity: 1,
        }
    }
}

/// The pre-optimization resolution: linear scan of `functions` then a
/// `label_offsets` probe. Mirrors exactly what the dispatch ops did before
/// `resolve_function`. Kept here only as the bench baseline.
fn scan_resolve(module: &DreamModule, name: &AtomIndex, arity: u32) -> Option<usize> {
    module
        .functions
        .iter()
        .find(|f| f.name == *name && f.arity == arity)
        .and_then(|f| module.label_offsets.get(&f.entry).copied())
}

fn bench_call_resolution(c: &mut Criterion) {
    let fixture = ResolveFixture::new();

    let mut group = c.benchmark_group("call_resolution_200_funcs");

    // Baseline: the O(n) scan the dispatch ops used to run per call.
    group.bench_function("scan_on", |b| {
        b.iter(|| {
            let ip = scan_resolve(
                black_box(&fixture.module),
                black_box(&fixture.target_name),
                black_box(fixture.target_arity),
            );
            black_box(ip);
        });
    });

    // Optimized: the O(1) per-module cache. First call builds the index;
    // criterion's warmup amortizes that, so the measured steady state is a
    // single hash probe (the per-call cost a boot-time call storm pays).
    group.bench_function("cache_on", |b| {
        b.iter(|| {
            let ip = black_box(&fixture.module).resolve_function(
                black_box(&fixture.target_name),
                black_box(fixture.target_arity),
            );
            black_box(ip);
        });
    });

    group.finish();
}

// ---------------------------------------------------------------------------
// Benchmark: boolean atom guard identity
// ---------------------------------------------------------------------------
//
// `is_boolean` is a hot guard opcode. The former path projected an AtomIndex
// from the immediate term and compared its UTF-8 name with "true"/"false".
// The production path compares the canonical immediate word with the cached
// boolean words. Keep the former predicate here as a measurable baseline.

fn string_is_boolean(value: &Term) -> bool {
    matches!(
        value.view(),
        ReprView::Atom(atom) if matches!(atom.atom().as_str(), "true" | "false")
    )
}

fn bench_boolean_identity(c: &mut Criterion) {
    let true_atom = Term::cached_true();
    let non_atom = Term::int(1);
    // Initialize both cached identities before either timed path.
    assert_eq!(true_atom.as_boolean(), Some(true));
    assert_eq!(Term::cached_false().as_boolean(), Some(false));

    let mut group = c.benchmark_group("boolean_atom_guard");
    group.bench_function("string_projection/true", |b| {
        b.iter(|| black_box(string_is_boolean(black_box(&true_atom))));
    });
    group.bench_function("canonical_word/true", |b| {
        b.iter(|| black_box(black_box(&true_atom).as_boolean().is_some()));
    });
    group.bench_function("string_projection/non_atom", |b| {
        b.iter(|| black_box(string_is_boolean(black_box(&non_atom))));
    });
    group.bench_function("canonical_word/non_atom", |b| {
        b.iter(|| black_box(black_box(&non_atom).as_boolean().is_some()));
    });
    group.finish();
}

criterion_group!(
    benches,
    bench_interp,
    bench_fib,
    bench_list_walk,
    bench_select_val,
    bench_call_resolution,
    bench_boolean_identity
);
criterion_main!(benches);
