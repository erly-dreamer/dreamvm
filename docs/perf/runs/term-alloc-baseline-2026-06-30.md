# Term construction + clone/drop baseline -- run 2026-06-30

The first measured baseline for arc A (`investigate-later.md` #1 "bench first":
Arc-refcount + per-term malloc + flat tuples -- the largest plausible win
OUTSIDE the dispatch loop). This is the dated PROVENANCE artifact (verbatim
criterion medians) for the new `dreamvm-term/benches/term_alloc.rs` meter. The
ANALYSIS lives in `investigate-later.md` (`### A`); this file is the audit
record it points back to. Re-run retires + replaces this file (one current
provenance artifact at a time).

## Host + method

Shared dev box (Linux x86_64, 32 CPUs), otherwise idle. Criterion, 100 samples,
0.5s warm-up + 2.0s measurement per shape (a quick-look pass, not the long
default; medians are stable to the reported precision but treat the last digit
as noise). Two builds:

- **default** (Box-RAII): `clone` is a fresh deep copy (`boxed_alloc` +
  `clone_boxed`).
- **`unsafe-arena`** (the SHIPPED copying-collector flip): `clone` is
  `Arc::increment_strong_count` -- one atomic RMW, no copy.

```
cargo bench -p dreamvm-term --bench term_alloc -- --warm-up-time 0.5 --measurement-time 2.0
cargo bench -p dreamvm-term --bench term_alloc --features unsafe-arena -- --warm-up-time 0.5 --measurement-time 2.0
```

## clone_drop -- the headline (median ns)

| shape      | default (deep copy) | unsafe-arena (atomic RMW) | flip speedup |
|------------|--------------------:|--------------------------:|-------------:|
| small_tuple| 23.6                | 8.6                       | 2.7x         |
| record5    | 28.2                | 8.6                       | 3.3x         |
| cons8      | 86.2                | 2.5                       | 34x          |
| flatmap8   | 62.3                | 8.6                       | 7.2x         |
| flatmap32  | 216.7               | 8.6                       | 25x          |
| hamtmap64  | 20.5                | 8.6                       | 2.3x         |
| nested     | 208.4               | 8.6                       | 24x          |

Under the flip, `clone_drop` is a near-constant ~8.6 ns atomic RMW pair for
every boxed shape, INDEPENDENT of structure size (cons8 is 2.5 ns -- cons cells
ride the cheaper slab-pool path). The default's deep copy scales with structure
(flatmap32 217 ns, nested 208 ns). The one default outlier is `hamtmap64`
(20.5 ns): a >32-entry HAMT already structurally shares, so cloning its root is
near-O(1) even in the deep-copy build -- the in-place evidence that structural
sharing is the right tool above the small-map limit.

## construct -- the tradeoff the meter surfaces (median ns)

| shape      | default | unsafe-arena | arena vs default |
|------------|--------:|-------------:|-----------------:|
| small_tuple| 19.5    | 20.3         | ~flat            |
| record5    | 21.3    | 21.4         | ~flat            |
| cons8      | 42.4    | 135.2        | 3.2x SLOWER      |
| flatmap8   | 138.1   | 118.3        | ~1.2x faster     |
| flatmap32  | 492.6   | 441.2        | ~1.1x faster     |
| hamtmap64  | 2589    | 2613         | ~flat            |
| nested     | 96.5    | 317.8        | 3.3x SLOWER      |

The arena FRONT-LOADS cost into construction for cons-heavy shapes (cons8, the
cons-list `nested`) -- the slab-pool's per-cell bookkeeping -- to make clone
cheap. Build-once-share-many workloads (messages, ETS, assigns) win big; a
build-heavy-throwaway intermediate-cons fold pays the construction tax. This is
a genuine lever for the arc-A refcount work to weigh, not a free win.

## First win applied: box the cold giant `Boxed` variants

`Boxed` is allocated for EVERY boxed term, and its size is the max over all
variants. Measured: `size_of::<Boxed>()` was **136 bytes**, set ENTIRELY by one
cold variant -- `Fun(FunClosure)` (136 B, env `Vec` + lambda metadata). The next
was the magic-ref payload (64 B, ETS match-spec / regex only -- rare). Boxing
both (`Fun(Box<FunClosure>)`, `MagicRef(Box<(Ref, MagicPayload)>)`) drops `Boxed`
to the `Ref` floor:

```
size_of::<Boxed>():  136  ->  72 (box Fun)  ->  56 (box MagicRef)   [-59%]
```

`Ref` (48 B) stays inline -- it is the largest HOT variant (every monitor /
spawn / `make_ref`). A `boxed_stays_at_the_ref_floor` test now guards against
silent re-inflation.

Construct delta (default state, median ns, baseline `Boxed`=136 -> `Boxed`=56):

| shape       | before | after | delta      |
|-------------|-------:|------:|-----------:|
| small_tuple | 19.5   | 13.5  | -31%       |
| record5     | 21.3   | 16.8  | -21%       |
| flatmap8    | 138.1  | 129.1 | -7%        |
| nested      | 96.5   | 89.6  | -7%        |
| cons8       | 42.4   | 38.3  | ~noise (cons uses the ConsCell arena, not Boxed) |

The measured construct win is from boxing `Fun` (the 136->72 step); the further
72->56 (`MagicRef`) reads ~flat in this alloc-then-free hot-loop microbench --
its value is the cache-density floor for a real LIVE working set (56 vs 136 B
per boxed term, more terms per line/page), which this microbench cannot see.
Downstream green: dreamvm-interp 513, dreamvm-etf 77, dreamvm-ets 565, both flip
states.

## What this unblocks next

arc A now has a meter AND its first banked win. Before/after of the remaining
cluster (non-atomic refcount for scheduler-local terms, per-term malloc
batching, the flat-tuple double-alloc fix `Tuple(Vec<Term>)` -> inline
header+slots) shows up directly here. Next: a single-key map-read alloc bench
(the `get_map_elements` buffer papercut) would extend the same meter to the
interp side, so that cluster lands measured rather than blind.
