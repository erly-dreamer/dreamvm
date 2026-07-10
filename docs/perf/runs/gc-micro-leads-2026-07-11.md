# GC micro-leads (lane GC2): Region::len O(1) cache + reclaim_dead boxed-skip

Lane GC2. The two measured `dreamvm-gc` micro-leads that
`gc-region-retention-2026-07-10.md` sized and handed off (its "leads
observed" section, leads 1-2). Both reproduce on current main (reset to
`8c7596c0`) AFTER the #30 filter-cascade fix that voided the region-retention
lever -- these two survive it because they are pure per-cell GC overhead, not
young-region slab churn. Both landed, each its own commit, each measured
independently.

**Headline:** both leads are real and BIGGER than sized. Lead 1 (`Region::len`
cache) is the ~2% the doc predicted; lead 2 (`reclaim_dead` boxed-skip) sized
at ~8% self-time but delivers **-10.6% / -14.5%** instructions on the sieve
rows, because skipping the dead-cell walk removes not just `reclaim_dead`'s own
self-time but the `Term::drop` / `classify_word` callees the walk drove.
Cumulative on sieve: **-12.2% (16000) / -16.2% (30000)**. The boxed-heavy
control (`ping_pong`, where the skip does NOT fire and only the per-bump flag
cost is paid) is neutral to 0.01% -- the per-cons cost the retention doc warned
about does not materialise.

## Method

- Binaries: three RELEASE builds of `-p dreamvm-cli`, default features
  (`unsafe-arena unsafe-jit embedded-otp embedded-elixir`), `RUSTUP_TOOLCHAIN=
  1.94.0`, kept as three distinct saved binaries so a background rebuild cannot
  swap the measured path (the region-retention doc's lesson):
  - `dreamvm-baseline` -- current main @ `8c7596c0`.
  - `dreamvm-lead1` -- + the `Region::len` cache commit.
  - `dreamvm-lead2` -- + the `reclaim_dead` boxed-skip commit.
- Counters: `perf stat -e instructions:u`, interleaved A/B (A B A B ...),
  min + median of 9-11 rounds. `instructions:u` is deterministic here (A/A
  smoke test: 0.002% spread) and is the load-robust verdict signal; wall
  (ms) is color only.
- Each lead measured against the PRE-change binary: lead 1 = baseline vs
  lead1; lead 2 = lead1 vs lead2. Cumulative = baseline vs lead2.
- Rows (the brief's set): `sieve:run/1` at the status size 16000 (the skip-fires
  pure-list row) and 30000 (denser, for signal); `gc_stress:run/2 500 0` (GC
  trigger, no cons cells -- a null control) and `ping_pong_bench:run/1 10000`
  (gen_server messages/tuples -> boxed heads -> the skip does NOT fire, so this
  is the pure per-bump-cost control). Results verified before timing: sieve
  1862 primes (byte-matches OTP), gc_stress 377250, ping_pong 10000.

## Lead 1 -- `Region::len` O(1) cache (commit: perf(term))

**Premise (re-verified on current main): HOLDS.** `Region::len()` summed every
slab's cursor, O(slabs). `cheney_collect_with_start` re-reads `to_space.len()`
on EVERY cursor iteration (the Cheney `alloc` cursor), making the to-space scan
O(cells x slabs); `reclaim_dead` and the verifiers read it once each. The
region-retention profile put `Region::len` at 1.88% self-time; the A/B confirms
it almost exactly.

**Change:** carry a running `total_len` on `Region`, incremented once per
`bump` (the sole cell-count mutation -- slabs are never dropped individually,
only the whole region via `bulk_reclaim`), so `len()` is O(1). Invariant
`total_len == slabs.iter().map(Slab::len).sum()` pinned by a roll-over unit
test.

| row              | baseline ins  | lead1 ins     | delta    |
| ---------------- | ------------: | ------------: | -------: |
| sieve 16000      |   844,197,893 |   828,337,185 | **-1.88%** |
| sieve 30000      | 2,171,640,674 | 2,128,928,323 | **-1.97%** |
| gc_stress 500    |    95,966,214 |    95,997,500 | +0.03% (noise) |
| ping_pong 10000  | 1,087,959,489 | 1,085,189,023 | -0.26% |

A pure win: the change only removes work (an O(slabs) loop -> a field read) and
adds one `+= 1` on the bump path, which is invisible. Neutral where there is
little to scan (gc_stress: no cons; ping_pong: small old region).

## Lead 2 -- `reclaim_dead` boxed-head skip (commit: perf(gc))

**Premise (re-verified): HOLDS, and the win is larger than sized.**
`reclaim_dead` walked EVERY dead from-space cell -- reconstitute head + tail as
`Term`s, classify, drop -- purely to fire the resource drop hook and free boxed
payloads. For a pure-list region (every head an immediate int, every tail
cons/nil: sieve, most list-heavy code) the walk frees nothing. The retention
doc sized `reclaim_dead` self-time at 7.74%; the measured win is larger because
the walk also drives `Term::drop` (6.83%) and `classify_word`/`tagged::view`,
all removed when the walk is skipped.

**Change:** track on `Region` whether any cell was ever bumped with a BOXED
(`0b000`-tagged) head or tail (`saw_boxed`, set branchlessly in `bump` via a
bitwise-`|` of two tag compares). A boxed word is the only word whose
reclamation needs work; the class of a word (boxed / cons / immediate) is
invariant under the GC's in-place rewrites (which only relocate cons pointers),
so `bump` is the complete place to set it. `reclaim_dead` early-returns when
`saw_boxed` is false. Conservative: any boxed word entering the region -- live
OR dead -- forces the full walk, so a payload is never leaked. Two unit tests
pin both arms (mixed region still reclaims its lone resource cell; pure list
reports `saw_boxed = false`).

Measured against `dreamvm-lead1` (so this isolates the skip on top of the len
cache):

| row              | lead1 ins     | lead2 ins     | delta    |
| ---------------- | ------------: | ------------: | -------: |
| sieve 16000      |   828,332,237 |   740,890,476 | **-10.56%** |
| sieve 30000      | 2,128,900,249 | 1,819,740,964 | **-14.52%** |
| gc_stress 500    |    95,964,350 |    95,977,434 | +0.01% (noise) |
| ping_pong 10000  | 1,085,510,837 | 1,085,555,543 | +0.004% (min); -0.01% (median) |

**The load-bearing control is `ping_pong`:** its gen_server tuples/messages are
boxed, so `saw_boxed` is true and the skip does NOT fire -- it pays only the
per-bump flag cost the retention doc flagged as the risk. That cost is
indistinguishable from noise (+0.004% min / -0.01% median), so the branchless
two-tag-compare on the 14-17% `Region::bump` hot path is free at this
resolution. Wall time also moved on the skip-fires rows (sieve 30000 median
131 -> 107 ms), consistent with the instruction drop.

## Cumulative (baseline -> lead2)

| row         | baseline ins  | lead2 ins     | delta    |
| ----------- | ------------: | ------------: | -------: |
| sieve 16000 |   844,197,893 |   740,890,476 | **-12.24%** |
| sieve 30000 | 2,171,640,674 | 1,819,740,964 | **-16.20%** |

## Correctness / validation

GC changes are UB-critical under the moving collector; the full matrix the
brief specified ran green:

- **`just gate`** (fmt-check + clippy `-D warnings` + `cargo xtask
  check-layers` + fixture/trace-oracle provenance): ok. Additional
  `cargo clippy --features unsafe-arena` on gc/term/interp (the default gate
  lints the flip-OFF build; this lints the changed arena code): clean.
- **Both flip states green**, `dreamvm-gc` + `dreamvm-term` + `dreamvm-interp`:
  - flip ON (`--features unsafe-arena`): 1088 tests, 1088 passed.
  - flip OFF (default): 1088 tests, 1088 passed.
  The GC differential/oracle sweeps are inside this set (`interp_oracle_passes`,
  `string_differential_oracle`, `dreamvm-term::golden_vectors`,
  `term_ordering_property`, `gc_reduction_count_oracle`).
- **dreamvm full-VM integration suite** (real `.beam`, flip ON default): 538
  passed, 4 skipped, 0 failed -- including the GC-heavy
  `sustained_map_churn_bounded_heap`, `application_deep_conformance`,
  tftp/httpd differentials. A wrong reclaim would surface as corruption here.
- **New unit tests:** `dreamvm-term::arena_kernel`
  `cached_len_tracks_the_per_slab_sum_across_rollovers`; `dreamvm-gc::collector`
  `boxed_skip_never_swallows_a_resource_reclaim` +
  `boxed_skip_fires_on_a_pure_list_region`.
- **Miri** (`cargo +nightly miri test -p dreamvm-gc --features unsafe-arena`,
  the GC-cycle UAF class): 6/6 of the reclaim/relocation UAF tests pass, 0
  failed, no use-after-free / UB -- `boxed_skip_never_swallows_a_resource_reclaim`
  + `boxed_skip_fires_on_a_pure_list_region` (both skip arms),
  `old_to_young_edge_is_rewritten_across_consecutive_minor_gcs`,
  `old_boxed_interior_young_edge_is_rewritten_across_consecutive_minor_gcs`,
  `shared_box_survives_a_siblings_drop`, `dead_cells_are_not_copied`. (The
  benign integer-to-pointer-cast warnings are the pre-existing
  exposed-provenance idiom, not errors.)
- **ASan** (nightly `-Zsanitizer=address`, `unsafe-arena` default, the arc-A /
  UAF gate): `trace_config_uaf.escript` -- all 5 static-store sites survived, 0
  aborts, exit 0; `sieve:run/1 16000` (skip-fires: reclaim_dead skip active,
  1862 primes), `gc_stress:run/2 500` (377250), and `ping_pong_bench:run/1
  10000` (skip-OFF boxed path, 10000) all ran under ASan with correct results
  and 0 sanitizer aborts. A wrongly-skipped reclaim would dangle a boxed
  payload and abort here; it does not.
- **`cargo test --workspace --no-run`** (test-target-only breakage): ok
  (exit 0, all test targets compile).

## Notes for #59 (term-building arena) -- observed from inside the collector

Concrete facts for the queued design-first task #59 (bump-heap decode/build
path to kill the per-node `boxed_alloc`), gathered while in the region/reclaim
code. NOT starting #59; recording so the design does not re-derive them.

- **The `Region` arena is CONS-ONLY.** It bumps 16-byte `ConsCell`s
  (4096 cells / 64 KiB slabs, bump-and-discard, no per-cell free-list). Boxed
  payloads (tuples, maps, binaries, funs, bigints) are NOT arena-resident --
  they are `Arc<Boxed>` RAII, referenced from cons cells by a `0b000` word.
  A decode/build arena for boxed NODES is therefore a SEPARATE allocation
  regime from this cons Region, not an extension of it.
- **`saw_boxed` now cheaply answers "did this region touch any boxed
  payload".** A decode heap that wants to know whether a built region is
  pure-cons (skippable on reclaim) already has the signal; the same one-bit,
  bump-set discipline generalises to a decode arena.
- **Refcount constraint the build path must preserve.** Cons cells are NOT
  refcounted (cons `Clone` shares the cell, `Drop` is a no-op under the flip);
  boxed payloads ARE (`Arc<Boxed>`, shared by word-copy clone across processes /
  ETS / persistent_term). `reclaim_dead` fires the drop hook exactly once per
  dead cell that DIRECTLY owns a boxed head -- so a bump-build path that
  constructs boxed nodes must keep the `Arc` semantics and the off-heap rule
  (HamtMap/shared interiors are `Box`-RAII, never arena-resident; section
  9.9.2) or the in-place moving trace will alias a shared node.
- **The bump hot path cost a decode-into-arena would inherit.** `Region::bump`
  is 14-17% self-time: per-cell `ptr::write` head+tail + one
  `expose_provenance` (load-bearing for the provenance round-trip -- a build
  path cannot skip it without breaking `with_exposed_provenance_mut` recovery).
  A decode-heap that builds directly into the arena pays this per node; the win
  it chases is eliminating the SEPARATE `boxed_alloc` malloc per node, not the
  cons bump.

## Disposition

- Lead 1 (`Region::len` cache): LANDED. Clean ~2%, zero risk.
- Lead 2 (`reclaim_dead` boxed-skip): LANDED. -10.6% / -14.5% sieve, neutral
  boxed control. Larger than sized (removes the walk's callees too).
- Lead 3 from the retention doc (fresh-slab no-zero, <0.5%, needs `MaybeUninit`
  unsafe): NOT chased, as that doc recommended. Record-only.
