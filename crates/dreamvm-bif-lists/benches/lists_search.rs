//! Criterion bench for the hot `lists:*` search BIFs.
//!
//! Perf lever: `docs/perf/experiments/lists-hot-bifs.md`. Measures
//! `lists:member/2`, `lists:keyfind/3`, `lists:keysearch/3`, and
//! `lists:keymember/3` across realistic list sizes (10/100/1000). Each
//! workload exercises the worst-case full-scan path so the per-element
//! iteration cost is the signal; the `hit_front` variants isolate the
//! early-exit cost (which exposes the unnecessary materialization the
//! streaming-scan lever removes).
//!
//! All measurements go through `BifTable::dispatch` -- the production
//! call path -- so the shim's per-call args clone is folded in. That
//! clone is invariant across A/B (it does not change when the BIF body
//! switches to borrowed iteration), so it drops out of the delta.
//!
//!   cargo bench -p dreamvm-bif-lists --bench lists_search

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use dreamvm_bif_lists::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::Term;
use erly_symbols::Atom;

/// Build a proper list of `n` distinct atom terms: `[a0, a1, ..., a{n-1}]`.
fn atom_list(n: usize) -> Term {
    let mut tail = Term::nil();
    for i in (0..n).rev() {
        let name = format!("a{i}");
        let atom = Atom::from_utf8(name.as_bytes()).expect("valid atom");
        tail = Term::cons(Term::atom(atom), tail);
    }
    tail
}

/// Build a proper list of `n` 2-tuples `[{key_i, val_i}, ...]` keyed by
/// distinct atoms. Mirrors the row-list shape `lists:keyfind/3` etc. scan
/// in real Erlang code (Ecto rows, Phoenix params, proplists).
fn tuple_list(n: usize) -> Term {
    let mut tail = Term::nil();
    for i in (0..n).rev() {
        let k = format!("k{i}");
        let v = format!("v{i}");
        let key = Atom::from_utf8(k.as_bytes()).expect("valid atom");
        let val = Atom::from_utf8(v.as_bytes()).expect("valid atom");
        let tup = Term::tuple(vec![Term::atom(key), Term::atom(val)]);
        tail = Term::cons(tup, tail);
    }
    tail
}

fn atom_term(s: &str) -> Term {
    Term::atom(Atom::from_utf8(s.as_bytes()).expect("valid atom"))
}

/// Dispatch `lists:Name/Arity` and panic on anything but a normal return --
/// the search BIFs never trap and never raise on these well-formed inputs.
fn dispatch(bif: &BifTable, name: &str, arity: u32, args: &[Term]) -> Term {
    let r = bif
        .lookup("lists", name, arity)
        .unwrap_or_else(|| panic!("lists:{name}/{arity} missing from BifTable"));
    match bif.dispatch(r, args) {
        Ok(NativeOutcome::Return(t)) => t,
        other => panic!("lists:{name}/{arity} unexpected outcome {other:?}"),
    }
}

const SIZES: &[usize] = &[10, 100, 1000];

fn bench_member(c: &mut Criterion) {
    let bif = BifTable::new();
    let mut group = c.benchmark_group("lists_member_2");
    for &n in SIZES {
        // Build args once. dispatch takes &[Term]; the shim clones each arg
        // internally on every call (the production per-call cost), so reusing
        // the slice isolates "shim clone + body work" without re-paying the
        // bench's own list-rebuild per iter.
        let list = atom_list(n);
        let needle_hit_back = atom_term(&format!("a{}", n - 1));
        let needle_miss = atom_term("zzz_not_present");
        let args_hit = vec![needle_hit_back.clone(), list.clone()];
        let args_miss = vec![needle_miss.clone(), list.clone()];
        group.bench_function(format!("hit_back/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "member", 2, black_box(&args_hit))));
        });
        group.bench_function(format!("miss/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "member", 2, black_box(&args_miss))));
        });
    }
    group.finish();
}

fn bench_keyfind(c: &mut Criterion) {
    let bif = BifTable::new();
    let mut group = c.benchmark_group("lists_keyfind_3");
    for &n in SIZES {
        let list = tuple_list(n);
        // Worst-case full scan: match at the LAST tuple.
        let key_back = atom_term(&format!("k{}", n - 1));
        // Best case: match at the FIRST tuple. Exposes the unnecessary
        // materialization term_to_vec does today: an early match still
        // pays the full O(n) head-clone + Vec push.
        let key_front = atom_term("k0");
        // Worst-case full scan: no match.
        let key_miss = atom_term("zzz_not_present");
        let n_term = Term::int(1);
        let args_front = vec![key_front.clone(), n_term.clone(), list.clone()];
        let args_back = vec![key_back.clone(), n_term.clone(), list.clone()];
        let args_miss = vec![key_miss.clone(), n_term.clone(), list.clone()];
        group.bench_function(format!("hit_front/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "keyfind", 3, black_box(&args_front))));
        });
        group.bench_function(format!("hit_back/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "keyfind", 3, black_box(&args_back))));
        });
        group.bench_function(format!("miss/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "keyfind", 3, black_box(&args_miss))));
        });
    }
    group.finish();
}

fn bench_keysearch(c: &mut Criterion) {
    let bif = BifTable::new();
    let mut group = c.benchmark_group("lists_keysearch_3");
    for &n in SIZES {
        let list = tuple_list(n);
        let key_miss = atom_term("zzz_not_present");
        let n_term = Term::int(1);
        let args_miss = vec![key_miss.clone(), n_term.clone(), list.clone()];
        // miss/1000 is the cleanest per-element signal (no result-construction
        // overhead: just the scan).
        group.bench_function(format!("miss/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "keysearch", 3, black_box(&args_miss))));
        });
    }
    group.finish();
}

fn bench_keymember(c: &mut Criterion) {
    let bif = BifTable::new();
    let mut group = c.benchmark_group("lists_keymember_3");
    for &n in SIZES {
        let list = tuple_list(n);
        let key_miss = atom_term("zzz_not_present");
        let n_term = Term::int(1);
        let args_miss = vec![key_miss.clone(), n_term.clone(), list.clone()];
        group.bench_function(format!("miss/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "keymember", 3, black_box(&args_miss))));
        });
    }
    group.finish();
}

fn bench_keytake(c: &mut Criterion) {
    let bif = BifTable::new();
    let mut group = c.benchmark_group("lists_keytake_3");
    for &n in SIZES {
        let list = tuple_list(n);
        let key_miss = atom_term("zzz_not_present");
        let n_term = Term::int(1);
        let args_miss = vec![key_miss.clone(), n_term.clone(), list.clone()];
        // miss is the clean signal: no result-tuple construction, so the
        // delta is purely the avoided `term_to_vec` materialisation.
        group.bench_function(format!("miss/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "keytake", 3, black_box(&args_miss))));
        });
    }
    group.finish();
}

criterion_group!(
    benches,
    bench_member,
    bench_keyfind,
    bench_keysearch,
    bench_keymember,
    bench_keytake,
);
criterion_main!(benches);
