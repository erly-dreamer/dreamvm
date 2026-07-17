//! Criterion bench for the hot `lists:*` search + key-mutation BIFs.
//!
//! Perf lever: `docs/perf/experiments/lists-hot-bifs.md`. Measures
//! `lists:member/2`, `lists:keyfind/3`, `lists:keysearch/3`, and
//! `lists:keymember/3` across realistic list sizes (10/100/1000). Each
//! workload exercises the worst-case full-scan path so the per-element
//! iteration cost is the signal; the `hit_front` variants isolate the
//! early-exit cost (which exposes the unnecessary materialization the
//! streaming-scan lever removes).
//!
//! The mutation BIFs (`lists:delete/2`, `lists:keydelete/3`,
//! `lists:keyreplace/4`, `lists:keystore/4`) are measured with the same
//! hit_front/hit_back/miss matrix: `hit_front` exposes the prefix-only rebuild
//! (a front match rebuilds zero prefix cells and reuses the suffix), `miss`
//! exposes the no-op return where semantics allow it.
//!
//! `lists:subtract/2` adds representative list-difference shapes:
//! an empty right-hand list, a miss, front/back removals, and a sparse
//! multi-removal case. These distinguish no-op return, suffix reuse, and
//! prefix rebuild costs.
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

fn list_from_terms(elems: Vec<Term>) -> Term {
    let mut tail = Term::nil();
    for elem in elems.into_iter().rev() {
        tail = Term::cons(elem, tail);
    }
    tail
}

/// Dispatch `lists:Name/Arity` and panic on anything but a normal return.
///
/// The benchmark sizes top out at 1,000 cells, so `lists:member/2` and
/// `lists:keyfind/3` complete within their first 64,000- and 40,000-cell
/// scheduler slices. The remaining search BIFs are currently non-yielding,
/// and none of these well-formed inputs raises.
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

fn bench_delete(c: &mut Criterion) {
    let bif = BifTable::new();
    let mut group = c.benchmark_group("lists_delete_2");
    for &n in SIZES {
        let list = atom_list(n);
        let elem_front = atom_term("a0");
        let elem_back = atom_term(&format!("a{}", n - 1));
        let elem_miss = atom_term("zzz_not_present");
        let args_front = vec![elem_front.clone(), list.clone()];
        let args_back = vec![elem_back.clone(), list.clone()];
        let args_miss = vec![elem_miss.clone(), list.clone()];
        group.bench_function(format!("hit_front/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "delete", 2, black_box(&args_front))));
        });
        group.bench_function(format!("hit_back/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "delete", 2, black_box(&args_back))));
        });
        group.bench_function(format!("miss/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "delete", 2, black_box(&args_miss))));
        });
    }
    group.finish();
}

fn bench_subtract(c: &mut Criterion) {
    let bif = BifTable::new();
    let mut group = c.benchmark_group("lists_subtract_2");
    for &n in SIZES {
        let lhs = atom_list(n);
        let rhs_empty = Term::nil();
        let rhs_miss = list_from_terms(vec![atom_term("zzz_not_present")]);
        let rhs_front = list_from_terms(vec![atom_term("a0")]);
        let rhs_back = list_from_terms(vec![atom_term(&format!("a{}", n - 1))]);
        let rhs_spread = list_from_terms(vec![
            atom_term("a0"),
            atom_term(&format!("a{}", n / 2)),
            atom_term(&format!("a{}", n - 1)),
        ]);
        let args_empty = vec![lhs.clone(), rhs_empty];
        let args_miss = vec![lhs.clone(), rhs_miss];
        let args_front = vec![lhs.clone(), rhs_front];
        let args_back = vec![lhs.clone(), rhs_back];
        let args_spread = vec![lhs.clone(), rhs_spread];
        group.bench_function(format!("empty_rhs/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "subtract", 2, black_box(&args_empty))));
        });
        group.bench_function(format!("miss/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "subtract", 2, black_box(&args_miss))));
        });
        group.bench_function(format!("remove_front/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "subtract", 2, black_box(&args_front))));
        });
        group.bench_function(format!("remove_back/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "subtract", 2, black_box(&args_back))));
        });
        group.bench_function(format!("remove_spread/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "subtract", 2, black_box(&args_spread))));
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

fn bench_keydelete(c: &mut Criterion) {
    let bif = BifTable::new();
    let mut group = c.benchmark_group("lists_keydelete_3");
    for &n in SIZES {
        let list = tuple_list(n);
        let n_term = Term::int(1);
        // hit_front: rebuild zero prefix, reuse suffix (near-free rebuild).
        let key_front = atom_term("k0");
        // hit_back: rebuild the whole prefix, reuse the empty suffix.
        let key_back = atom_term(&format!("k{}", n - 1));
        // miss: return the original list verbatim (no materialisation).
        let key_miss = atom_term("zzz_not_present");
        let args_front = vec![key_front.clone(), n_term.clone(), list.clone()];
        let args_back = vec![key_back.clone(), n_term.clone(), list.clone()];
        let args_miss = vec![key_miss.clone(), n_term.clone(), list.clone()];
        group.bench_function(format!("hit_front/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "keydelete", 3, black_box(&args_front))));
        });
        group.bench_function(format!("hit_back/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "keydelete", 3, black_box(&args_back))));
        });
        group.bench_function(format!("miss/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "keydelete", 3, black_box(&args_miss))));
        });
    }
    group.finish();
}

/// Replacement tuple for the keyreplace/keystore benches: a 2-tuple keyed by
/// the searched key (so a hit replaces, not just any tuple).
fn new_tuple_for(key: &Term) -> Term {
    Term::tuple(vec![key.clone(), atom_term("new_val")])
}

fn bench_keyreplace(c: &mut Criterion) {
    let bif = BifTable::new();
    let mut group = c.benchmark_group("lists_keyreplace_4");
    for &n in SIZES {
        let list = tuple_list(n);
        let n_term = Term::int(1);
        let key_front = atom_term("k0");
        let key_back = atom_term(&format!("k{}", n - 1));
        let key_miss = atom_term("zzz_not_present");
        let args_front = vec![
            key_front.clone(),
            n_term.clone(),
            list.clone(),
            new_tuple_for(&key_front),
        ];
        let args_back = vec![
            key_back.clone(),
            n_term.clone(),
            list.clone(),
            new_tuple_for(&key_back),
        ];
        let args_miss = vec![
            key_miss.clone(),
            n_term.clone(),
            list.clone(),
            new_tuple_for(&key_miss),
        ];
        group.bench_function(format!("hit_front/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "keyreplace", 4, black_box(&args_front))));
        });
        group.bench_function(format!("hit_back/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "keyreplace", 4, black_box(&args_back))));
        });
        group.bench_function(format!("miss/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "keyreplace", 4, black_box(&args_miss))));
        });
    }
    group.finish();
}

fn bench_keystore(c: &mut Criterion) {
    let bif = BifTable::new();
    let mut group = c.benchmark_group("lists_keystore_4");
    for &n in SIZES {
        let list = tuple_list(n);
        let n_term = Term::int(1);
        let key_front = atom_term("k0");
        let key_back = atom_term(&format!("k{}", n - 1));
        let key_miss = atom_term("zzz_not_present");
        let args_front = vec![
            key_front.clone(),
            n_term.clone(),
            list.clone(),
            new_tuple_for(&key_front),
        ];
        let args_back = vec![
            key_back.clone(),
            n_term.clone(),
            list.clone(),
            new_tuple_for(&key_back),
        ];
        // miss appends: keystore materialises the whole list + adds new_tuple.
        let args_miss = vec![
            key_miss.clone(),
            n_term.clone(),
            list.clone(),
            new_tuple_for(&key_miss),
        ];
        group.bench_function(format!("hit_front/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "keystore", 4, black_box(&args_front))));
        });
        group.bench_function(format!("hit_back/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "keystore", 4, black_box(&args_back))));
        });
        group.bench_function(format!("miss/{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "keystore", 4, black_box(&args_miss))));
        });
    }
    group.finish();
}

criterion_group!(
    benches,
    bench_member,
    bench_delete,
    bench_subtract,
    bench_keyfind,
    bench_keysearch,
    bench_keymember,
    bench_keytake,
    bench_keydelete,
    bench_keyreplace,
    bench_keystore,
);
criterion_main!(benches);
