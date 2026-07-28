// Criterion benchmark: ETS read-path scaling under the `read_concurrency` hint.
//
// PURPOSE -- the measurement-first rig for the `read_concurrency` perf lever.
// It answers one question with numbers: does DREAM's ETS read path SCALE when
// many schedulers read concurrently from one table, and does the
// `read_concurrency` table option have an observable effect?
//
// # Background
//
// OTP's `{read_concurrency, true}` is a creation-only hint that a table is
// read-heavy from many schedulers; OTP then ensures reads do not block each
// other (a read-preferring structure for the hash backend, and an equivalent
// for the ordered_set tree backend). DREAM's wave-1 pass sharded the hash
// backend (set/bag/duplicate_bag); this rig was extended to `ordered_set` to
// drive the wave-2 read-friendly ordered backend (keyed lookup is the primary
// signal, range query is the mnesia-shape secondary signal).
//
// # What is measured
//
// A table is prefilled, then N worker threads each perform a fixed
// PER_THREAD_OPS batch of reads (keyed lookup OR a bounded range `select`) in
// parallel. The reported time is the wall-clock for one parallel batch
// (barrier-released start, barrier-joined end). With PER_THREAD_OPS fixed, the
// curve is read directly:
//   - FLAT wall as N rises  -> reads scale (no cross-reader contention);
//   - RISING wall as N rises -> reads serialize (contention on a shared lock).
//
// # Worker pool (NOT spawn-per-iteration)
//
// The N workers are spawned ONCE per case and barrier-synced across criterion
// iterations. Spawning inside `b.iter` (the obvious shape) would put ~30us of
// thread-spawn per worker inside the timed region, dwarfing the per-thread ETS
// work at high reader counts and making the bench measure `clone` of a thread
// handle, not ETS. The barrier pool keeps the timed region to two barrier
// waits + the parallel read bodies.
//
// # Cases
//
//   set/{1,2,4,8,16,32}r_rwc     -- hash sharded backend (wave-1 reference).
//   set/{1,2,4,8,16,32}r_plain    -- single-lock hash backend (the contrast).
//   oset/{1,2,4,8,16,32}r_rwc     -- ordered read-friendly backend (wave-2).
//   oset/{1,2,4,8,16,32}r_plain   -- single-lock BTree (current ordered_set).
//   oset_range/{1,2,4,8,16,32}r_rwc   -- bounded-range `select` on wave-2.
//   oset_range/{1,2,4,8,16,32}r_plain -- bounded-range `select` on single-lock.
//
// HOW TO READ IT: run `cargo bench -p dreamvm-ets --bench ets_read_concurrency`.
// A flat `rwc` curve vs a rising `plain` curve is the observable effect of the
// flag. Do NOT headline a single run -- mark "needs quiet-host A/B" (CPU
// governor is powersave; relative A/B is sound, absolute wall is not).
//
// DISCIPLINE: this drives the real `EtsRegistry` over real tables (no mock).

#![allow(missing_docs)]

use std::hint::black_box;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};
use std::thread::{self, JoinHandle};

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use dreamvm_ets::{EtsRegistry, TableOptions, TableType, vec_to_list};
use dreamvm_term::{OffHeapTerm, Pid as ErlPid, Term, VmIdentityDomain};
use erly_symbols::Atom;

/// Lookups EACH worker performs per timed iteration (keyed shape). Fixed across
/// reader counts so each thread does the same amount of work; the wall-clock
/// then directly reflects contention (flat = parallel, rising = serialized).
const PER_THREAD_OPS_KEYED: usize = 4_000;

/// Range `select`s EACH worker performs per timed iteration (range shape).
/// Smaller than the keyed count: each range op scans a ~100-object window, so
/// the per-op cost is ~100x a keyed lookup; 200 keeps the batch meaningful
/// without inflating absolute wall past the keyed cases.
const PER_THREAD_OPS_RANGE: usize = 200;

/// Rows prefilled into the table. Large enough that lookups touch distinct
/// cache lines (the lock counter is the only shared word), small enough to
/// stay in cache.
const PREFILL: i64 = 4_000;

/// Inclusive `[lo, hi]` key window each range-select covers (`mnesia`-shape).
const RANGE_LO: i64 = 1_000;
const RANGE_HI: i64 = 1_099;

fn owner_pid() -> ErlPid {
    test_domain().mint_pid(1, 0).expect("benchmark owner")
}

fn test_domain() -> &'static VmIdentityDomain {
    static DOMAIN: std::sync::OnceLock<VmIdentityDomain> = std::sync::OnceLock::new();
    DOMAIN.get_or_init(VmIdentityDomain::new)
}

fn new_registry() -> EtsRegistry {
    EtsRegistry::new(test_domain().clone())
}

fn table_name(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("valid ascii atom"))
}

fn atom(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("valid ascii atom"))
}

/// Build the match-spec term for a bounded-key range select:
///   `[{{'$1','_'},[{'>=','$1',LO},{'=<','$1',HI}],['$_']}]`
/// which `MatchSpec::key_range` lifts to `range_objects` on `ordered_set`.
fn range_spec(lo: i64, hi: i64) -> Term {
    let head = Term::tuple(vec![atom("$1"), atom("_")]);
    let g_ge = Term::tuple(vec![atom(">="), atom("$1"), Term::int(lo)]);
    let g_le = Term::tuple(vec![atom("=<"), atom("$1"), Term::int(hi)]);
    let clause = Term::tuple(vec![
        head,
        vec_to_list(vec![g_ge, g_le]),
        vec_to_list(vec![atom("$_")]),
    ]);
    vec_to_list(vec![clause])
}

/// Build a registry with one prefilled table of the given type + read_conc flag.
fn registry_with_table(name: &str, ttype: TableType, read_conc: bool) -> Arc<EtsRegistry> {
    let mut reg = new_registry();
    reg.new_table(
        table_name(name),
        TableOptions {
            table_type: ttype,
            named_table: true,
            read_concurrency: read_conc,
            ..TableOptions::default()
        },
        owner_pid(),
    )
    .expect("table creation must succeed");
    let owner = owner_pid();
    let tid = table_name(name);
    for k in 0..PREFILL {
        let obj = Term::tuple(vec![Term::int(k), Term::int(k)]);
        reg.insert(&tid, &owner, obj).expect("prefill insert");
    }
    Arc::new(reg)
}

/// One worker body for the KEYED shape: `ops` keyed lookups cycling through the
/// prefilled key range (every lookup hits a present key).
fn lookup_body(reg: &EtsRegistry, name: &str, owner: &ErlPid, ops: usize) {
    let tid = table_name(name);
    for i in 0..ops {
        let key = Term::int(i as i64 % PREFILL);
        let _ = black_box(reg.lookup(&tid, owner, key).expect("lookup"));
    }
}

/// One worker body for the RANGE shape: `ops` bounded range selects, each
/// covering the fixed `[RANGE_LO, RANGE_HI]` window.
fn range_body(reg: &EtsRegistry, name: &str, owner: &ErlPid, ops: usize, spec: &Term) {
    let tid = table_name(name);
    for _ in 0..ops {
        let _ = black_box(reg.select(&tid, owner, spec).expect("range select"));
    }
}

/// A persistent worker pool: `n` threads are spawned once and barrier-synced
/// per iteration, so the timed region contains NO thread spawn.
struct WorkerPool {
    threads: Vec<JoinHandle<()>>,
    start: Arc<Barrier>,
    end: Arc<Barrier>,
    shutdown: Arc<AtomicBool>,
}

impl WorkerPool {
    /// Spawn `n` workers (n >= 1). Each iteration, every worker runs `body`
    /// exactly once between the start and end barriers.
    fn new(n: usize, body: Arc<impl Fn() + Send + Sync + 'static + ?Sized>) -> Self {
        assert!(n >= 1);
        let start = Arc::new(Barrier::new(n + 1));
        let end = Arc::new(Barrier::new(n + 1));
        let shutdown = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::with_capacity(n);
        for _ in 0..n {
            let (start, end, shutdown, body) =
                (start.clone(), end.clone(), shutdown.clone(), body.clone());
            threads.push(thread::spawn(move || {
                loop {
                    start.wait();
                    if shutdown.load(Ordering::Acquire) {
                        break;
                    }
                    body();
                    end.wait();
                }
            }));
        }
        WorkerPool {
            threads,
            start,
            end,
            shutdown,
        }
    }

    /// Run one parallel iteration: release the workers, wait for all to finish.
    /// This is the entirety of the criterion-timed region.
    fn run_iter(&self) {
        self.start.wait();
        self.end.wait();
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        // One last barrier release so each worker observes `shutdown` and exits.
        self.start.wait();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// The read shape a combo drives.
#[derive(Clone, Copy)]
enum Shape {
    /// `ets:lookup/2` cycling through present keys.
    Keyed,
    /// `ets:select/2` with a bounded key-range match spec (the mnesia win).
    Range,
}

/// Run one (table_type, read_conc, shape) combo across `reader_counts`.
fn bench_combo<M: criterion::measurement::Measurement>(
    group: &mut criterion::BenchmarkGroup<'_, M>,
    ttype: TableType,
    read_conc: bool,
    shape: Shape,
    owner: &ErlPid,
    reader_counts: &[usize],
) {
    let table_tag = match (ttype, &shape) {
        (TableType::Set, Shape::Keyed) => "set",
        (TableType::OrderedSet, Shape::Keyed) => "oset",
        (TableType::OrderedSet, Shape::Range) => "oset_range",
        _ => unreachable!("bench combo not configured for this type/shape"),
    };
    let suffix = if read_conc { "rwc" } else { "plain" };
    let reg = registry_with_table(&format!("{table_tag}_{suffix}"), ttype, read_conc);
    let (ops, spec) = match shape {
        Shape::Keyed => (PER_THREAD_OPS_KEYED, None),
        Shape::Range => (
            PER_THREAD_OPS_RANGE,
            Some(OffHeapTerm::detach(&range_spec(RANGE_LO, RANGE_HI))),
        ),
    };
    for &threads in reader_counts {
        let label = format!("{table_tag}/{threads}r_{suffix}");
        let body: Arc<dyn Fn() + Send + Sync> = {
            let reg = reg.clone();
            let owner = owner.clone();
            let spec = spec.clone();
            Arc::new(move || match shape {
                Shape::Keyed => lookup_body(&reg, &format!("{table_tag}_{suffix}"), &owner, ops),
                Shape::Range => range_body(
                    &reg,
                    &format!("{table_tag}_{suffix}"),
                    &owner,
                    ops,
                    spec.as_ref().expect("range spec built above").as_term(),
                ),
            })
        };
        let pool = WorkerPool::new(threads, body);
        group.bench_with_input(BenchmarkId::from_parameter(&label), &threads, |b, _| {
            b.iter(|| pool.run_iter());
        });
    }
}

fn bench_read_scale(c: &mut Criterion) {
    let owner = owner_pid();
    let reader_counts: &[usize] = &[1, 2, 4, 8, 16, 32];
    let mut group = c.benchmark_group("ets_rwc_read_scale");

    // Wave-1 reference: set keyed lookup, rwc (sharded hash) vs plain (single lock).
    bench_combo(
        &mut group,
        TableType::Set,
        true,
        Shape::Keyed,
        &owner,
        reader_counts,
    );
    bench_combo(
        &mut group,
        TableType::Set,
        false,
        Shape::Keyed,
        &owner,
        reader_counts,
    );

    // Wave-2: ordered_set keyed lookup, rwc (read-friendly ordered backend) vs
    // plain (single-lock BTree).
    bench_combo(
        &mut group,
        TableType::OrderedSet,
        true,
        Shape::Keyed,
        &owner,
        reader_counts,
    );
    bench_combo(
        &mut group,
        TableType::OrderedSet,
        false,
        Shape::Keyed,
        &owner,
        reader_counts,
    );

    // Wave-2: ordered_set bounded range select (mnesia-shape), rwc vs plain.
    bench_combo(
        &mut group,
        TableType::OrderedSet,
        true,
        Shape::Range,
        &owner,
        reader_counts,
    );
    bench_combo(
        &mut group,
        TableType::OrderedSet,
        false,
        Shape::Range,
        &owner,
        reader_counts,
    );

    group.finish();
}

criterion_group!(benches, bench_read_scale);
criterion_main!(benches);
