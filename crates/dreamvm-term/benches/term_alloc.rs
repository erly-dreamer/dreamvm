// Criterion benchmark for intra-process term cost: per-term CONSTRUCTION
// (malloc + the flat-tuple double-alloc) and boxed-term CLONE/DROP (the atomic
// `Arc` refcount RMW pair under the copying-collector flip).
//
// This is the meter for arc A in `docs/perf/investigate-later.md` -- the doc's
// #1 "bench first" cluster (the largest plausible win OUTSIDE the dispatch
// loop): "Arc-refcount + per-term malloc + flat tuples -- a record/map/tuple-
// allocation bench (NOT fib/sieve, which stay immediate)."
//
// It is distinct from `term_copy`, which measures `copy_into`, the CROSS-arena
// deep copy a message send pays into the receiver. This bench measures what a
// term costs just being BUILT and SHARED within one process -- the cost arc A
// targets (`tagged.rs::boxed_clone_word`, the per-variant `boxed_alloc`).
//
// Two flip states, both interesting:
//   * default (Box-RAII): `clone` is a fresh DEEP COPY (`boxed_alloc` +
//     `clone_boxed`); `construct` allocs per boxed node.
//   * `--features unsafe-arena` (the shipped copying-collector path): `clone`
//     is `Arc::increment_strong_count` -- a single atomic RMW, no copy. This
//     is the "atomic refcount on every boxed clone/drop" arc A flags; the
//     before/after of any refcount-strategy change shows up here.
//
//   cargo bench -p dreamvm-term --bench term_alloc
//   cargo bench -p dreamvm-term --bench term_alloc --features unsafe-arena
//
// Shapes mirror real intra-process values:
//   small_tuple    -- {1, 2}: the flat-tuple double-alloc case (arc A: a
//                     2-tuple = a `Vec` alloc INSIDE a boxed alloc).
//   record5        -- {tag, a, b, c, d}: a 5-field Erlang record (the common
//                     gen_server/LiveView state shape).
//   cons8          -- an 8-element proper list (an iolist-ish payload).
//   flatmap8/32    -- a small (sorted-Vec) map (gen_server state / assigns).
//   hamtmap64      -- a large (HAMT) map (> 32 entries: Phoenix.Presence).
//   nested         -- a tuple of two short lists (a structured record).

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use dreamvm_term::Term;

fn small_tuple() -> Term {
    Term::tuple(vec![Term::int(1), Term::int(2)])
}

// {tag, a, b, c, d} -- a 5-field record (gen_server / LiveView state).
fn record5() -> Term {
    Term::tuple(vec![
        Term::int(0),
        Term::int(1),
        Term::int(2),
        Term::int(3),
        Term::int(4),
    ])
}

fn cons(n: usize) -> Term {
    let mut t = Term::nil();
    for i in (0..n).rev() {
        t = Term::cons(Term::int(i as i64), t);
    }
    t
}

fn nested() -> Term {
    Term::tuple(vec![cons(8), cons(8)])
}

fn flatmap(n: usize) -> Term {
    let pairs: Vec<(Term, Term)> = (0..n)
        .map(|i| (Term::int(i as i64), Term::int((i * 10) as i64)))
        .collect();
    Term::map_from_pairs(pairs)
}

// Each closure builds ONE term of the named shape; the bench times the build.
type Builder = (&'static str, fn() -> Term);

const BUILDERS: &[Builder] = &[
    ("small_tuple", small_tuple),
    ("record5", record5),
    ("cons8", || cons(8)),
    ("flatmap8", || flatmap(8)),
    ("flatmap32", || flatmap(32)),
    ("hamtmap64", || flatmap(64)),
    ("nested", nested),
];

// Construction: the per-term malloc (+ the flat-tuple double-alloc). The build
// result is black-boxed and dropped each iteration, so this also folds in the
// matching free -- the alloc/free churn a build-heavy loop actually pays.
fn bench_construct(c: &mut Criterion) {
    let mut group = c.benchmark_group("construct");
    for (name, build) in BUILDERS {
        group.bench_function(*name, |b| {
            b.iter(|| black_box(black_box(build)()));
        });
    }
    group.finish();
}

// Clone + drop: the clone names the same payload (refcount bump under
// `unsafe-arena`) or deep-copies it (default Box-RAII); the clone drops at the
// end of each iteration, so this isolates the clone/drop PAIR -- exactly the
// "atomic refcount on every boxed clone/drop" arc A targets.
fn bench_clone_drop(c: &mut Criterion) {
    let mut group = c.benchmark_group("clone_drop");
    for (name, build) in BUILDERS {
        let term = build();
        group.bench_function(*name, |b| {
            b.iter(|| black_box(black_box(&term).clone()));
        });
    }
    group.finish();
}

criterion_group!(benches, bench_construct, bench_clone_drop);
criterion_main!(benches);
