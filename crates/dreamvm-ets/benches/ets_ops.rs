// Criterion benchmark: ETS operation throughput under contention.
//
// PURPOSE -- this is a MEASUREMENT rig, not a pass/fail test. It exists to
// answer one question with numbers: does DREAM's current ETS locking show the
// write/read contention that would JUSTIFY the deferred CATree backend and the
// `decentralized_counters` work? Those features are v0.6/v0.7-CONTINGENT in
// `docs/crates/dreamvm-ets.md`, with the explicit trigger "concurrent scheduler
// benchmarks show contention." This rig is that benchmark.
//
// # The lock topology being measured
//
// DREAM's ETS is two nested locks (see `crates/dreamvm-ets/src/table.rs`):
//   1. `EtsRegistry` holds `Arc<RwLock<Table>>` per table -- the outer lock.
//      `insert`/`lookup`/`update_counter` take this as a READ (shared) lock.
//   2. `Table.inner: RwLock<TableBackend>` -- the inner data lock. The actual
//      `HashMap`/`BTreeMap` mutation takes this as a WRITE (exclusive) lock.
//
// So N concurrent writers to ONE table all pass the outer read lock freely and
// then SERIALISE on the single inner write lock. That single inner lock is
// precisely what OTP's CATree shards (per-key sub-locks + lock-free reads) and
// what `decentralized_counters` sidesteps for `update_counter`. If the
// contended-writer cases below scale POORLY with thread count while the
// single-writer baseline and the read-only cases scale well, that is the
// contention signal that fires the CATree / decentralized_counters trigger.
//
// # Cases and the trigger each informs
//
//   insert/set/1w       -- single-writer insert baseline (set table).
//   insert/set/4w       -- 4 writers hammering ONE set table. Contended inner
//                          write lock. CONTRAST vs 1w informs the CATree trigger.
//   insert/oset/4w      -- same, ordered_set (BTreeMap backend). The ordered
//                          backend's write lock is the CATree-for-ordered case.
//   insert/set/4w_rwc   -- 4 writers, table created with {write_concurrency,true}
//                          + {read_concurrency,true}. The flags are ACCEPTED and
//                          stored today but have NO structural effect (still one
//                          RwLock). This case measures whether honouring the
//                          flags is currently a no-op -- it should match 4w. A
//                          real CATree would make THIS case scale; the gap
//                          between 4w_rwc and 4w (≈0 today) is the headroom.
//   counter/1w          -- single-writer update_counter baseline.
//   counter/4w_shared   -- 4 writers incrementing ONE shared counter key. Worst
//                          case for the single inner lock; the decentralized_
//                          counters trigger reads exactly this contrast vs 1w.
//   counter/4w_disjoint -- 4 writers, each its own counter key. Same inner lock,
//                          disjoint keys -- isolates LOCK contention from KEY
//                          contention (a CATree splits the lock by key; this
//                          shows how much a per-key shard could recover).
//   lookup/set/1r       -- single-reader lookup baseline.
//   lookup/set/4r       -- 4 concurrent readers (RwLock read lock). Should scale
//                          near-linearly already (shared read lock); confirms the
//                          read path is NOT the bottleneck (read_concurrency's
//                          CATree benefit is mostly about NOT blocking readers
//                          behind writers, measured by the mixed case).
//   mixed/set/3r1w      -- 3 readers + 1 writer on one set table. Readers block
//                          behind the writer's inner write lock -- the
//                          reader-starvation pattern read_concurrency targets.
//
// HOW TO READ IT: run `cargo bench -p dreamvm-ets --bench ets_ops`. Compare each
// `Nw`/`Nr` case against its `1w`/`1r` baseline. Near-flat per-op time as
// threads rise = the lock is not the bottleneck (no CATree justification yet).
// Per-op time that rises ~linearly with writer count = serialisation on the
// single inner lock = the contention that fires the CATree / decentralized_
// counters CONTINGENT trigger. Criterion stores its own baselines across runs;
// do NOT hard-code numbers here.
//
// DISCIPLINE: this drives the REAL `EtsRegistry` over real `Arc<RwLock<Table>>`
// tables (no mock -- a bench over a mock would measure the mock). Each iteration
// does a fixed BATCH of ops per thread so the timed quantity is comparable
// across thread counts (criterion divides by iterations, not by op count, so we
// keep the per-iteration op total constant per case).

#![allow(missing_docs)]

use std::hint::black_box;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use dreamvm_ets::{
    EtsRegistry, TableOptions, TableType, WriteConcurrency, compile_match_spec,
    compile_match_spec_cached,
};
use dreamvm_term::{Pid as ErlPid, Term, VmIdentityDomain};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Fixture helpers (constructed inputs over the real registry -- no .beam needed:
// the contention being measured is in the lock, below the BIF dispatch layer).
// ---------------------------------------------------------------------------

/// The number of operations EACH iteration performs in total, split evenly
/// across the worker threads. Holding the total constant keeps the per-iteration
/// wall-clock comparable across thread counts: the question is "does the same
/// amount of work get cheaper or more expensive as we add threads."
const OPS_PER_ITER: usize = 4_000;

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

fn opts(table_type: TableType, read_conc: bool, write_conc: bool) -> TableOptions {
    TableOptions {
        table_type,
        named_table: true,
        read_concurrency: read_conc,
        write_concurrency: if write_conc {
            WriteConcurrency::On
        } else {
            WriteConcurrency::Off
        },
        ..TableOptions::default()
    }
}

/// Build a registry with one freshly-created table. The table name is the tid we
/// resolve against in the timed loop (named-table lookup is O(1) and outside the
/// contended inner lock, so it does not skew the writer measurement).
fn registry_with_table(name: &str, table_type: TableType, rwc: bool) -> Arc<EtsRegistry> {
    let mut reg = new_registry();
    reg.new_table(table_name(name), opts(table_type, rwc, rwc), owner_pid())
        .expect("table creation must succeed");
    Arc::new(reg)
}

/// A `{Key, Value}` object for set/ordered_set insertion.
fn pair(key: i64, val: i64) -> Term {
    Term::tuple(vec![Term::int(key), Term::int(val)])
}

/// A `{Key, 0}` counter seed object.
fn counter_seed(key: i64) -> Term {
    Term::tuple(vec![Term::int(key), Term::int(0)])
}

// ---------------------------------------------------------------------------
// Worker bodies -- each runs `ops` operations against the shared registry.
// ---------------------------------------------------------------------------

/// Insert `ops` distinct `{thread*ops + i, i}` pairs (disjoint keys per thread,
/// so the only contention is the inner write LOCK, not key collisions).
fn insert_worker(reg: &EtsRegistry, name: &str, owner: &ErlPid, thread_id: usize, ops: usize) {
    let tid = table_name(name);
    let base = (thread_id * ops) as i64;
    for i in 0..ops {
        reg.insert(&tid, owner, pair(base + i as i64, i as i64))
            .expect("insert must succeed");
    }
}

/// `update_counter` `ops` times on `key` (shared or disjoint depending on caller).
fn counter_worker(reg: &EtsRegistry, name: &str, owner: &ErlPid, key: i64, ops: usize) {
    let tid = table_name(name);
    let incr = Term::int(1);
    for _ in 0..ops {
        // /4 form: insert {key,0} default if missing, then +1. Exercises the
        // update_counter write path (the decentralized_counters target).
        reg.update_counter(&tid, owner, Term::int(key), &incr, Some(counter_seed(key)))
            .expect("update_counter must succeed");
    }
}

/// `lookup` `ops` times on keys that all exist (read-lock path).
fn lookup_worker(reg: &EtsRegistry, name: &str, owner: &ErlPid, key_span: i64, ops: usize) {
    let tid = table_name(name);
    for i in 0..ops {
        let key = Term::int(i as i64 % key_span);
        let _ = black_box(
            reg.lookup(&tid, owner, key)
                .expect("lookup must succeed (key present or absent both ok)"),
        );
    }
}

/// Run `threads` copies of `body` (each given its 0-based thread id), join all.
/// `ops_total` is split evenly; the spawning thread participates as worker 0 so
/// a 1-thread case has zero spawn overhead in the timed region.
fn fan_out<F>(threads: usize, ops_total: usize, body: F)
where
    F: Fn(usize, usize) + Sync,
{
    let per = ops_total / threads;
    thread::scope(|scope| {
        for t in 1..threads {
            let body = &body;
            scope.spawn(move || body(t, per));
        }
        // Worker 0 runs on the current thread.
        body(0, per);
    });
}

// ---------------------------------------------------------------------------
// Benchmark groups
// ---------------------------------------------------------------------------

fn bench_insert(c: &mut Criterion) {
    let mut group = c.benchmark_group("ets_insert");
    let owner = owner_pid();

    // set, single writer (baseline) and 4 writers (contended inner write lock).
    for &threads in &[1usize, 4] {
        let reg = registry_with_table("ins_set", TableType::Set, false);
        let label = format!("set/{threads}w");
        group.bench_with_input(BenchmarkId::from_parameter(&label), &threads, |b, &n| {
            b.iter(|| {
                fan_out(n, OPS_PER_ITER, |t, ops| {
                    insert_worker(&reg, "ins_set", &owner, t, ops);
                });
            });
        });
    }

    // ordered_set, 4 writers (BTreeMap backend under the same single inner lock).
    {
        let reg = registry_with_table("ins_oset", TableType::OrderedSet, false);
        group.bench_with_input(BenchmarkId::from_parameter("oset/4w"), &4usize, |b, &n| {
            b.iter(|| {
                fan_out(n, OPS_PER_ITER, |t, ops| {
                    insert_worker(&reg, "ins_oset", &owner, t, ops);
                });
            });
        });
    }

    // set, 4 writers, write_concurrency + read_concurrency flags ON. Today this
    // is structurally identical to set/4w (the flags are stored but inert); the
    // gap vs set/4w is the headroom a real CATree would unlock.
    {
        let reg = registry_with_table("ins_set_rwc", TableType::Set, true);
        group.bench_with_input(
            BenchmarkId::from_parameter("set/4w_rwc"),
            &4usize,
            |b, &n| {
                b.iter(|| {
                    fan_out(n, OPS_PER_ITER, |t, ops| {
                        insert_worker(&reg, "ins_set_rwc", &owner, t, ops);
                    });
                });
            },
        );
    }

    group.finish();
}

fn bench_counter(c: &mut Criterion) {
    let mut group = c.benchmark_group("ets_counter");
    let owner = owner_pid();

    // Single writer baseline.
    {
        let reg = registry_with_table("cnt_1w", TableType::Set, false);
        group.bench_with_input(BenchmarkId::from_parameter("1w"), &1usize, |b, &n| {
            b.iter(|| {
                fan_out(n, OPS_PER_ITER, |_t, ops| {
                    counter_worker(&reg, "cnt_1w", &owner, 0, ops);
                });
            });
        });
    }

    // 4 writers, ONE shared key: maximal inner-lock contention + same-key churn.
    {
        let reg = registry_with_table("cnt_shared", TableType::Set, false);
        group.bench_with_input(
            BenchmarkId::from_parameter("4w_shared"),
            &4usize,
            |b, &n| {
                b.iter(|| {
                    fan_out(n, OPS_PER_ITER, |_t, ops| {
                        counter_worker(&reg, "cnt_shared", &owner, 0, ops);
                    });
                });
            },
        );
    }

    // 4 writers, DISJOINT keys: same inner lock, no key collision. Isolates lock
    // contention from key contention (a per-key CATree shard would split this).
    {
        let reg = registry_with_table("cnt_disjoint", TableType::Set, false);
        group.bench_with_input(
            BenchmarkId::from_parameter("4w_disjoint"),
            &4usize,
            |b, &n| {
                b.iter(|| {
                    fan_out(n, OPS_PER_ITER, |t, ops| {
                        counter_worker(&reg, "cnt_disjoint", &owner, t as i64, ops);
                    });
                });
            },
        );
    }

    group.finish();
}

fn bench_lookup(c: &mut Criterion) {
    let mut group = c.benchmark_group("ets_lookup");
    let owner = owner_pid();
    const PREFILL: i64 = 1_000;

    // Prefill helper: one table, PREFILL rows, shared across the read cases.
    let prefill = |name: &str| -> Arc<EtsRegistry> {
        let reg = registry_with_table(name, TableType::Set, true);
        let tid = table_name(name);
        for k in 0..PREFILL {
            reg.insert(&tid, &owner, pair(k, k))
                .expect("prefill insert");
        }
        reg
    };

    // 1 reader (baseline) and 4 concurrent readers (shared read lock -- should
    // scale near-linearly; confirms reads are NOT the bottleneck).
    for &threads in &[1usize, 4] {
        let reg = prefill("look_set");
        let label = format!("set/{threads}r");
        group.bench_with_input(BenchmarkId::from_parameter(&label), &threads, |b, &n| {
            b.iter(|| {
                fan_out(n, OPS_PER_ITER, |_t, ops| {
                    lookup_worker(&reg, "look_set", &owner, PREFILL, ops);
                });
            });
        });
    }

    group.finish();
}

fn bench_mixed(c: &mut Criterion) {
    let mut group = c.benchmark_group("ets_mixed");
    let owner = owner_pid();
    const PREFILL: i64 = 1_000;

    // 3 readers + 1 writer on one set table: readers contend with the writer's
    // inner WRITE lock (reader-starvation pattern read_concurrency targets).
    let reg = registry_with_table("mix_set", TableType::Set, true);
    {
        let tid = table_name("mix_set");
        for k in 0..PREFILL {
            reg.insert(&tid, &owner, pair(k, k))
                .expect("prefill insert");
        }
    }

    group.bench_function("set/3r1w", |b| {
        b.iter(|| {
            let per = OPS_PER_ITER / 4;
            // One writer flag so readers can spin a bounded amount; we keep the
            // op budget fixed (per * 4) regardless, matching the other cases.
            let stop = AtomicBool::new(false);
            thread::scope(|scope| {
                // Writer (thread 0).
                let reg_w = &reg;
                let owner_w = &owner;
                let stop_w = &stop;
                scope.spawn(move || {
                    insert_worker(reg_w, "mix_set", owner_w, 7, per);
                    stop_w.store(true, Ordering::Release);
                });
                // 3 readers.
                for _ in 0..3 {
                    let reg_r = &reg;
                    let owner_r = &owner;
                    scope.spawn(move || {
                        lookup_worker(reg_r, "mix_set", owner_r, PREFILL, per);
                    });
                }
            });
            black_box(stop.load(Ordering::Acquire));
        });
    });

    group.finish();
}

// ---------------------------------------------------------------------------
// Match-spec recompilation cost on the (now keyed-fast-pathed) select path.
//
// Question this answers: with the keyed fast path in place, a keyed `select/2`
// no longer scans -- it does ONE bound-key lookup. So the per-call
// `compile_match_spec` re-parse (DREAM stores the SOURCE spec, not a compiled
// program, and re-parses every call) may now be the DOMINANT cost of a keyed
// query. Three bars isolate it:
//   match_spec/compile_only        -- `compile_match_spec(&spec)`, a full
//                                     re-parse. What every `select` used to do.
//   match_spec/cached_compile_only -- `compile_match_spec_cached(&spec)` on a
//                                     warm memo. What `select` does now.
//   match_spec/keyed_select        -- full `select/2`: cached compile +
//                                     bound_key + lookup + run guards/body on
//                                     the matched object.
//   match_spec/lookup_floor        -- raw `lookup/2`, the spec-free keyed floor.
// compile_only minus cached_compile_only is what the memo saves per call;
// cached_compile_only over keyed_select is what the spec handling still costs a
// keyed query. Both belong in the memo's doc comment, and neither should be
// stated from memory -- run the bars.
// ---------------------------------------------------------------------------
fn bench_match_spec(c: &mut Criterion) {
    let mut group = c.benchmark_group("match_spec");
    let owner = owner_pid();
    const PREFILL: i64 = 1_000;
    const KEY: i64 = 500;

    let reg = registry_with_table("ms_set", TableType::Set, true);
    let tid = table_name("ms_set");
    for k in 0..PREFILL {
        reg.insert(&tid, &owner, pair(k, k))
            .expect("prefill insert");
    }

    // Phoenix.Registry-shaped keyed spec: head pins keypos 1 to a literal,
    // returns the whole object. `[{ {KEY, '$2'}, [], ['$_'] }]`.
    let var2 = Term::atom(Atom::from_utf8(b"$2").expect("atom"));
    let all = Term::atom(Atom::from_utf8(b"$_").expect("atom"));
    let head = Term::tuple(vec![Term::int(KEY), var2]);
    let clause = Term::tuple(vec![head, Term::nil(), list_of(vec![all])]);
    let spec = list_of(vec![clause]);
    let key = Term::int(KEY);

    group.bench_function("compile_only", |b| {
        b.iter(|| {
            let ms = compile_match_spec(black_box(&spec)).expect("compiles");
            black_box(ms);
        });
    });
    // The memo hit. `select` and its siblings all go through
    // `compile_match_spec_cached`, so THIS -- not `compile_only` -- is the spec
    // cost inside `keyed_select`; the pair is what says how much the memo saves.
    group.bench_function("cached_compile_only", |b| {
        // Warm the thread-local memo so the timed loop measures hits.
        black_box(compile_match_spec_cached(&spec).expect("compiles"));
        b.iter(|| {
            let ms = compile_match_spec_cached(black_box(&spec)).expect("compiles");
            black_box(ms);
        });
    });
    group.bench_function("keyed_select", |b| {
        b.iter(|| {
            let r = reg
                .select(black_box(&tid), &owner, black_box(&spec))
                .expect("select");
            black_box(r);
        });
    });
    group.bench_function("lookup_floor", |b| {
        b.iter(|| {
            let r = reg
                .lookup(black_box(&tid), &owner, black_box(key.clone()))
                .expect("lookup");
            black_box(r);
        });
    });

    group.finish();
}

// ---------------------------------------------------------------------------
// traversal/* + delete/* -- the `ets:first/1` + `ets:next/2` stepwise walk and
// the keyed-delete path it is traded against.
//
// A stepwise traversal is the one ETS read whose per-step cost depends on the
// storage's ability to say "the entry after this one" without a scan. OTP's
// `db_next_hash` hashes the key, walks its bucket chain and advances to the
// next non-empty slot, so a full walk is O(N) for the whole traversal. A
// backend that has to find the key by scanning makes the same walk O(N^2).
//
//   traversal/set/5000       -- full first+next walk, single-map hash backend.
//   traversal/set_rwc/5000   -- same, 16-shard read_concurrency backend (a scan
//                               bounded by one shard is still a scan).
//   traversal/oset/5000      -- ordered_set control: the AVL backend already
//                               answers `next` by comparison search, so this
//                               case is the shape a hash walk should match.
//   delete/set/5000          -- delete every key one at a time. The traversal
//                               fix is paid for here if the entry-removal
//                               primitive gets more expensive, so it is
//                               measured alongside rather than assumed neutral.
//   delete/set_fixed/5000    -- same, under `safe_fixtable/2`. A fixed table
//                               must keep its iteration order stable across
//                               deletes, so this path does different work.
//
// Run: `cargo bench -p dreamvm-ets --bench ets_ops -- traversal delete`.
// ---------------------------------------------------------------------------

/// Keys prefilled for the traversal / delete cases. 5000 is large enough that a
/// per-step scan separates from a per-step constant by three orders of
/// magnitude, and small enough that the O(N^2) case still finishes.
const WALK_KEYS: i64 = 5_000;

fn end_of_table() -> Term {
    Term::atom(Atom::from_utf8(b"$end_of_table").expect("atom"))
}

/// Prefill a fresh registry + table with `WALK_KEYS` `{K, K}` pairs.
fn walk_registry(name: &str, table_type: TableType, rwc: bool) -> Arc<EtsRegistry> {
    let reg = registry_with_table(name, table_type, rwc);
    let tid = table_name(name);
    let owner = owner_pid();
    for k in 0..WALK_KEYS {
        reg.insert(&tid, &owner, pair(k, k))
            .expect("prefill insert");
    }
    reg
}

/// Walk the whole table with `first/1` + `next/2`, returning the key count seen.
fn full_walk(reg: &EtsRegistry, tid: &Term, owner: &ErlPid) -> usize {
    let eot = end_of_table();
    let mut seen = 0usize;
    let mut key = reg.first(tid, owner).expect("first");
    while key != eot {
        seen += 1;
        key = reg.next(tid, owner, key).expect("next");
    }
    seen
}

fn bench_traversal(c: &mut Criterion) {
    let mut group = c.benchmark_group("traversal");
    let owner = owner_pid();

    for (label, name, table_type, rwc) in [
        ("set/5000", "walk_set", TableType::Set, false),
        ("set_rwc/5000", "walk_set_rwc", TableType::Set, true),
        ("oset/5000", "walk_oset", TableType::OrderedSet, false),
    ] {
        let reg = walk_registry(name, table_type, rwc);
        let tid = table_name(name);
        group.bench_function(label, |b| {
            b.iter(|| {
                let seen = full_walk(black_box(&reg), black_box(&tid), &owner);
                assert_eq!(seen, WALK_KEYS as usize);
                black_box(seen)
            });
        });
    }

    group.finish();
}

fn bench_delete(c: &mut Criterion) {
    let mut group = c.benchmark_group("delete");
    let owner = owner_pid();

    // Unfixed: the ordinary keyed-erase path.
    group.bench_function("set/5000", |b| {
        b.iter_batched(
            || walk_registry("del_set", TableType::Set, false),
            |reg| {
                let tid = table_name("del_set");
                for k in 0..WALK_KEYS {
                    reg.delete_key(&tid, &owner, Term::int(k))
                        .expect("delete_key");
                }
                black_box(reg)
            },
            criterion::BatchSize::PerIteration,
        );
    });

    // Fixed: `safe_fixtable/2` held across the whole delete sweep, the shape a
    // safe delete-while-traversing loop produces.
    group.bench_function("set_fixed/5000", |b| {
        b.iter_batched(
            || {
                let reg = walk_registry("del_set_fixed", TableType::Set, false);
                reg.safe_fixtable(
                    &table_name("del_set_fixed"),
                    &owner,
                    &Term::atom(Atom::from_utf8(b"true").expect("atom")),
                )
                .expect("fix");
                reg
            },
            |reg| {
                let tid = table_name("del_set_fixed");
                for k in 0..WALK_KEYS {
                    reg.delete_key(&tid, &owner, Term::int(k))
                        .expect("delete_key");
                }
                black_box(reg)
            },
            criterion::BatchSize::PerIteration,
        );
    });

    group.finish();
}

/// Build a proper Erlang list term from a Vec (the bench needs `[..]` spec
/// terms; `Term::list`-style helper kept local to avoid leaking it crate-wide).
fn list_of(items: Vec<Term>) -> Term {
    let mut acc = Term::nil();
    for item in items.into_iter().rev() {
        acc = Term::cons(item, acc);
    }
    acc
}

criterion_group!(
    benches,
    bench_insert,
    bench_counter,
    bench_lookup,
    bench_mixed,
    bench_match_spec,
    bench_traversal,
    bench_delete
);
criterion_main!(benches);
