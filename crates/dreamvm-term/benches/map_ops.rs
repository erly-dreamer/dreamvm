// Criterion benchmark for map point-lookup and single-key insert cost across
// the flat-vs-HAMT representation boundary -- the large-map (Phoenix.Presence
// many-users) lever.
//
// DREAM backs maps with <= 32 entries as a sorted `Vec` (`Repr::Map`) and maps
// with > 32 entries as a HAMT (`Repr::HamtMap`, `imbl::HashMap`), matching OTP's
// `MAP_SMALL_MAP_LIMIT` (`erts/emulator/beam/erl_map.h:96`). The flat backing is
// O(log n) lookup (binary search) but O(n) insert (shift in a sorted Vec); the
// HAMT backing is O(log32 n) for both. This bench documents that crossing the
// 32-entry boundary does NOT turn insert into an O(n) cliff -- the win this lane
// was dispatched to confirm.
//
// The lookup/insert shapes mirror the interpreter's `get_map_elements` /
// `put_map_assoc` opcode paths (`dreamvm-interp/src/dispatch/maps.rs`): flat maps
// binary-search a sorted slice then shift-insert; HAMT maps `get`/`insert` on the
// persistent `imbl::HashMap`.
//
// Run with:
//   cargo bench -p dreamvm-term --bench map_ops
//
// Sizes straddle the boundary so the flat-insert O(n) growth and the HAMT-insert
// flat growth are both visible:
//   8, 32   -- flat (sorted-Vec) maps.
//   33, 256, 1024 -- HAMT maps (> 32 forces promotion).

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use dreamvm_term::{ReprView, Term};

/// Build a map `Term` with `n` integer pairs `(i, i*10)`. `Term::map_from_pairs`
/// promotes to a HAMT automatically once `n > 32`.
fn build_map(n: i64) -> Term {
    Term::map_from_pairs((0..n).map(|i| (Term::int(i), Term::int(i * 10))).collect())
}

/// Point lookup mirroring the `get_map_elements` opcode: binary-search a flat
/// map's sorted slice, or `get` a HAMT key.
fn map_lookup(map: &Term, key: &Term) -> Option<Term> {
    match map.view() {
        ReprView::Map(sm) => sm
            .as_slice()
            .binary_search_by(|(k, _)| k.cmp(key))
            .ok()
            .map(|idx| sm.as_slice()[idx].1.clone()),
        ReprView::HamtMap(hamt) => hamt.get(key).cloned(),
        _ => None,
    }
}

/// Single-key insert mirroring the `put_map_assoc` opcode: a flat map clones the
/// sorted Vec and shift-inserts (O(n)); a HAMT clones the persistent structure
/// and inserts (O(log32 n), structural share).
fn map_insert(map: &Term, key: Term, val: Term) -> Term {
    match map.view() {
        ReprView::Map(sm) => {
            let mut merged: Vec<(Term, Term)> = sm.as_slice().to_vec();
            match merged.binary_search_by(|(k, _)| k.cmp(&key)) {
                Ok(idx) => merged[idx].1 = val,
                Err(idx) => merged.insert(idx, (key, val)),
            }
            Term::map_from_sorted_unchecked(merged)
        }
        ReprView::HamtMap(_) => map
            .hamt_map_with_updates([(
                dreamvm_term::OffHeapTerm::detach(&key),
                dreamvm_term::OffHeapTerm::detach(&val),
            )])
            .expect("matched HAMT map"),
        _ => map.clone(),
    }
}

fn bench_lookup(c: &mut Criterion) {
    let mut group = c.benchmark_group("map_lookup");
    for &n in &[8_i64, 32, 33, 256, 1024] {
        let map = build_map(n);
        // Probe the median key (present) so the cost is the full search depth.
        let key = Term::int(n / 2);
        group.bench_with_input(BenchmarkId::from_parameter(n), &n, |b, _| {
            b.iter(|| black_box(map_lookup(black_box(&map), black_box(&key))));
        });
    }
    group.finish();
}

fn bench_insert(c: &mut Criterion) {
    let mut group = c.benchmark_group("map_insert_new_key");
    for &n in &[8_i64, 32, 33, 256, 1024] {
        let map = build_map(n);
        // Insert a brand-new key past the current max (worst case for the flat
        // shift-insert; neutral for the HAMT).
        group.bench_with_input(BenchmarkId::from_parameter(n), &n, |b, _| {
            b.iter(|| {
                black_box(map_insert(
                    black_box(&map),
                    black_box(Term::int(n + 1)),
                    black_box(Term::int(-1)),
                ))
            });
        });
    }
    group.finish();
}

criterion_group!(benches, bench_lookup, bench_insert);
criterion_main!(benches);
