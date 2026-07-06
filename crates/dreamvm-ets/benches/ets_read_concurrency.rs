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
// other (a read-preferring structure for the hash backend). DREAM accepted the
// flag historically but stored it inert (one `RwLock` per table backend). The
// deferral reason -- no concurrent schedulers -- is gone (ADR 0014 landed,
// steal-on default). This rig characterizes the read-scaling curve so the
// lever is justified or retired on evidence.
//
// # What is measured
//
// A `set` table is prefilled, then N worker threads each perform a fixed
// PER_THREAD_OPS batch of keyed lookups in parallel. The reported time is the
// wall-clock for one parallel batch (barrier-released start, barrier-joined
// end). With PER_THREAD_OPS fixed, the curve is read directly:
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
// waits + the parallel lookup bodies.
//
// # Cases
//
//   set/{1,2,4,8,16,32}r_rwc   -- table created with `read_concurrency` (the
//                                 sharded hash backend; the flag's effect).
//   set/{1,2,4,8,16,32}r_plain -- table with the flag OFF (single-lock hash).
//                                 Today this is the structural contrast; the
//                                 gap between the two curves is the headroom
//                                 the flag unlocks.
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
use dreamvm_ets::{EtsRegistry, TableOptions, TableType};
use dreamvm_term::Term;
use erly_symbols::{Atom, Pid as ErlPid};

/// Lookups EACH worker performs per timed iteration. Fixed across reader
/// counts so each thread does the same amount of work; the wall-clock then
/// directly reflects contention (flat = parallel, rising = serialized).
const PER_THREAD_OPS: usize = 4_000;

/// Rows prefilled into the table. Large enough that lookups touch distinct
/// cache lines (the lock counter is the only shared word), small enough to
/// stay in cache.
const PREFILL: i64 = 4_000;

fn owner_pid() -> ErlPid {
    let node = "nonode@nohost".parse::<Atom>().expect("valid node atom");
    ErlPid::new(node, 1, 0, 0)
}

fn table_name(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("valid ascii atom"))
}

/// Build a registry with one prefilled `set` table.
fn registry_with_table(name: &str, read_conc: bool) -> Arc<EtsRegistry> {
    let mut reg = EtsRegistry::new();
    reg.new_table(
        table_name(name),
        TableOptions {
            table_type: TableType::Set,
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

/// One worker body: `ops` keyed lookups cycling through the prefilled key
/// range (every lookup hits a present key).
fn lookup_body(reg: &EtsRegistry, name: &str, owner: &ErlPid, ops: usize) {
    let tid = table_name(name);
    for i in 0..ops {
        let key = Term::int(i as i64 % PREFILL);
        let _ = black_box(reg.lookup(&tid, owner, key).expect("lookup"));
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

fn bench_read_scale(c: &mut Criterion) {
    let owner = owner_pid();
    let reader_counts: &[usize] = &[1, 2, 4, 8, 16, 32];
    let mut group = c.benchmark_group("ets_rwc_read_scale");

    // read_concurrency ON -- the table the flag is meant to help.
    {
        let reg = registry_with_table("rwc_set", true);
        for &threads in reader_counts {
            let label = format!("set/{threads}r_rwc");
            let body: Arc<dyn Fn() + Send + Sync> = {
                let reg = reg.clone();
                let owner = owner.clone();
                Arc::new(move || lookup_body(&reg, "rwc_set", &owner, PER_THREAD_OPS))
            };
            let pool = WorkerPool::new(threads, body);
            group.bench_with_input(BenchmarkId::from_parameter(&label), &threads, |b, _| {
                b.iter(|| pool.run_iter());
            });
        }
    }

    // read_concurrency OFF -- the structural contrast.
    {
        let reg = registry_with_table("plain_set", false);
        for &threads in reader_counts {
            let label = format!("set/{threads}r_plain");
            let body: Arc<dyn Fn() + Send + Sync> = {
                let reg = reg.clone();
                let owner = owner.clone();
                Arc::new(move || lookup_body(&reg, "plain_set", &owner, PER_THREAD_OPS))
            };
            let pool = WorkerPool::new(threads, body);
            group.bench_with_input(BenchmarkId::from_parameter(&label), &threads, |b, _| {
                b.iter(|| pool.run_iter());
            });
        }
    }

    group.finish();
}

criterion_group!(benches, bench_read_scale);
criterion_main!(benches);
