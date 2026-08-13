// Criterion meter for the FunClosure construction-vs-share trade tracked in
// `docs/perf/investigate-later.md`.
//
// The cross-scheduler stress profile attributes ~9% to FunClosure clone/drop:
// a fun-carrying message pays a DEEP copy of the closure (env terms included)
// at every mailbox boundary, per BEAM message semantics. The candidate lever
// is arc-B-style SHARING (funs are immutable values), whose price would be
// detaching the env off-heap at CONSTRUCTION -- taxing every fun ever built to
// speed the ones that get sent. This meter provides the two sides of that
// trade for the design pass:
//
// - `construct/env{0,2,8}`: the cost every `make_fun3` pays today (the side a
//   detach-at-construction scheme would INCREASE).
// - `send_copy/...`: today's per-hop mailbox-boundary cost via `copy_into`
//   (the side sharing would collapse to a refcount bump), for immediate-only
//   and boxed (tuple-holding) envs.
//
//   cargo bench -p dreamvm-term --bench fun_closure
//   cargo bench -p dreamvm-term --bench fun_closure --features unsafe-arena
//
// Run under BOTH flip states: the trade only exists under the moving collector
// (RAII `copy_into` is `clone`), so the flip-ON numbers are the decision input
// and the flip-OFF ones the sanity floor.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use dreamvm_term::{Arena, AtomIndex, FunClosure, FunKind, Term};

fn atom(s: &str) -> AtomIndex {
    AtomIndex::pack(s.parse::<erly_symbols::Atom>().expect("atom"), 1, 0)
}

fn env(n: usize, boxed: bool) -> Vec<Term> {
    (0..n)
        .map(|i| {
            if boxed {
                Term::tuple(vec![Term::int(i as i64), Term::int((i * 7) as i64)])
            } else {
                Term::int(i as i64)
            }
        })
        .collect()
}

fn make(envv: Vec<Term>) -> Term {
    Term::fun(FunClosure {
        module: atom("bench_mod"),
        function: atom("-bench/1-fun-0-"),
        arity: 1,
        fun_label: 42,
        env: envv,
        index: 0,
        old_index: 0,
        old_uniq: 12345,
        new_uniq: None,
        kind: FunKind::Local,
        creator: None,
    })
}

fn construct(c: &mut Criterion) {
    let mut g = c.benchmark_group("construct");
    for n in [0usize, 2, 8] {
        g.bench_function(format!("env{n}"), |b| {
            b.iter(|| black_box(make(env(black_box(n), false))))
        });
    }
    g.finish();
}

fn send_copy(c: &mut Criterion) {
    let mut g = c.benchmark_group("send_copy");
    for (n, boxed, label) in [
        (0usize, false, "env0"),
        (2, false, "env2_imm"),
        (8, false, "env8_imm"),
        (2, true, "env2_tuple"),
        (8, true, "env8_tuple"),
    ] {
        let f = make(env(n, boxed));
        g.bench_function(label, |b| {
            b.iter(|| {
                let mut arena = Arena::current();
                black_box(black_box(&f).copy_into(&mut arena))
            })
        });
    }
    g.finish();
}

criterion_group!(benches, construct, send_copy);
criterion_main!(benches);
