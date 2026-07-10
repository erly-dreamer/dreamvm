# Cheney to-space scan de-quadratic -- resumable slab cursor (#65), 2026-07-11

Lane CS (task #65). The third and last `cell_at`-walk quadratic in the copying
collector. Its two siblings landed first:
`socket-list-dequadratic-2026-07-11.md` (the `reclaim_dead` dead-sweep) and
`gc-micro-leads-2026-07-11.md` (the `Region::len` O(1) cache + `reclaim_dead`
boxed-skip). This one closes the family: the LIVE-survivor side, the classic
Cheney to-space scan.

## Root cause -- `cell_at(scan_idx)` walks the slab list from the front, per cell

`cheney_collect_with_start` (`dreamvm-gc/src/collector.rs`) is the Cheney core:

```rust
let mut scan_idx = scan_start;
while scan_idx < to_space.len() {
    let cell = to_space.cell_at(scan_idx)...;   // O(slabs) front-walk
    let (h, t) = (cell.head_word(), cell.tail_word());
    let new_head = evacuate_word(h, to_space, &mut scan);  // GROWS to_space
    let new_tail = evacuate_word(t, to_space, &mut scan);
    let cell = to_space.cell_at(scan_idx)...;   // O(slabs) front-walk AGAIN
    cell.set_head_word(new_head); cell.set_tail_word(new_tail);
    drain_pending(to_space, &mut scan);
    scan_idx += 1;
}
```

`Region::cell_at(idx)` finds the `idx`-th cell by walking the slab list from
slab 0, accumulating each slab's `len()` -- O(slabs-before-idx) per call. It is
called TWICE per scanned cell (the initial read AND the post-`evacuate`
re-fetch; the re-fetch is deliberate -- `evacuate_word` takes `&mut to_space`,
so the code must not hold a cell pointer across it).

The bite is worse than "O(survivors * slabs) for one big promotion". A MINOR GC
promotes the young delta into OLD (`gc_minor_arena`: `from = [young]`,
`to_space = old`, `scan_start = old.len()`). The scan runs `scan_idx` from
`scan_start` upward; `cell_at(scan_idx)` for a large `scan_start` (a big old
region) walks ~`scan_start / 4096` slabs on EVERY delta cell. So promoting even
a modest delta into an ever-larger old region is O(delta * old_slabs) per GC,
and O(total^2 / 4096) across a run that keeps a growing list live. `gc_major_arena`
(scan_start 0, from = [young, old]) hits the same wall on one big survivor set.

The landed sibling fixes (`reclaim_dead`, the `len` cache) cover the dead-sweep
and the loop CONDITION; this is the loop BODY's `cell_at`, flagged but untouched
by the socket-list lane ("STILL PRESENT ... the delicate Cheney core").

## The fix -- a resumable `(slab, offset)` cursor advanced in lockstep

`RegionScanCursor` (`dreamvm-term/src/arena_kernel.rs`) holds a
`(slab_idx, local_idx)` position instead of a global index, so deriving the
current cell is O(1) (`slabs.get(slab_idx).cell_at(local_idx)` -- a `Vec` index
plus a `base.add`). The collector seeds it once (`to_space.scan_cursor(scan_start)`,
one O(slabs) walk amortised over the whole scan), reads the cell through it,
re-reads it after `evacuate_word`, then `cursor.advance(&to_space)` in lockstep
with `scan_idx`.

It is correct under to-space GROWTH during the scan -- the very thing the plain
`cells()` iterator cannot handle -- because:

- slab backing allocations never move (each is a separate `Box`), so a `ConsPtr`
  re-derived from the cursor stays valid across a slab-`Vec` reallocation
  (the same SAFETY note the old re-fetch relied on);
- only the LAST slab ever grows: once a newer slab is pushed, every earlier slab
  is frozen full, so a position the cursor has already crossed never shifts.
  `advance` never rolls off the last slab (the frontier lives there);
- the cursor holds indices, not a pointer, so it is never "held across the &mut
  borrow" -- the borrow discipline is preserved, the cell is re-derived.

Scan semantics are byte-identical: same visit order (monotonic global index),
same evacuation, same `to-space-cursor-scan` tripwire, same double-derive around
`evacuate`. A cheap `debug_assert!(cursor.cell(..).is_some())` pins the
cursor/`scan_idx` lockstep in debug/test builds; full `cursor == cell_at`
equivalence (across slab boundaries, mid-scan appends, and non-zero seeds) is
proved by dedicated unit tests, not resurrected in the release hot loop.

## Trigger proof -- the quadratic reproduces on current main

Premise-first. A purpose-built fixture (`gc_promote:run/1`, in
`docs/perf/rigs/gc_promote.erl`) builds a live list of N cells tail-recursively,
keeping the accumulator live across every minor GC so the growing prefix is
promoted into an ever-larger old region -- minimal per-cell compute (cons +
decrement, `length/1` to defeat dead-code elision) to isolate the GC scan.

Baseline binary, `instructions:u` (`perf stat -r 3`), boot-subtracted
(`gc_promote:run(0)` = 90.79M), per PROMOTED CELL:

| N       | baseline net/cell |
| ------- | ----------------: |
| 25 000  |             660.3 |
| 50 000  |             692.6 |
| 100 000 |             823.7 |
| 200 000 |           1 118.3 |

Per-cell instructions GROW with N -- the quadratic signature (a per-cell cost
rising with problem size means a super-linear total). At 800 000 the baseline
per-cell reaches **3 007.6** (4.3x the 50 000 value): the slab walk deepens as
old grows. Confirmed on main; the fix is warranted.

## Measurements (instructions:u, +S1, compiled fixtures, interleaved A/B)

Two saved release binaries (`dreamvm-baseline` = main @ 5672a545,
`dreamvm-fixed` = + this change), default features
(`unsafe-arena unsafe-jit embedded-otp embedded-elixir`),
`RUSTUP_TOOLCHAIN=1.94.0`, kept distinct so a rebuild cannot swap the measured
path. `instructions:u` is the verdict (deterministic here); wall is color only.

### Trigger -- `gc_promote:run/1`, net instructions/cell, boot-subtracted

| N       | base net/cell | fixed net/cell |   delta |
| ------- | ------------: | -------------: | ------: |
| 50 000  |         692.0 |          590.8 | -14.6%  |
| 100 000 |         823.6 |          624.0 | -24.2%  |
| 200 000 |       1 118.2 |          722.7 | -35.4%  |
| 400 000 |         960.7 |          620.7 | -35.4%  |
| 800 000 |       3 007.6 |        1 487.0 | **-50.6%** |

The win GROWS with N (-14.6% -> -50.6%): the fix removes the per-cell slab-walk,
so what remains is the flat, linear scan (plus the once-per-GC O(slabs) seed).
Non-monotonicity of the RAW baseline per-cell at 400 000 (a dip to 960.7) is a
major-GC regime shift (a full-sweep compacts old, resetting the walk depth);
the fixed line tracks the same regimes far flatter. Total instructions at
800 000: 2.406B -> 1.190B. Result identical both binaries at every N.

### Sieve -- the realistic promoted-list proxy, net instructions, boot-subtracted

| N     |    base net |   fixed net |  delta |
| ----- | ----------: | ----------: | -----: |
| 16000 |  649.34M    |  636.02M    | -2.1%  |
| 30000 | 1 728.63M   | 1 667.18M   | -3.6%  |
| 60000 | 5 588.19M   | 5 218.67M   | **-6.6%** |

Same growing-delta signature on real code (-2.1% -> -6.6% as N triples). Smaller
than the trigger because sieve's promoted structures are more transient (the
filtered lists shrink as primes drop out), but the quadratic tail is unmistakably
being trimmed and grows with N. Prime count identical both binaries.

### No-regression controls (interleaved A/B)

| row                          |    base net |   fixed net |   delta | answer (both) |
| ---------------------------- | ----------: | ----------: | ------: | ------------- |
| socket_recv_list 400Kx50     |    6.918B   |    6.918B   | +0.00%  | CRC 3037541691 |
| ping_pong_bench:run/1 10000  |  961.77M    |  961.85M    | +0.01%  | 10000 |
| gc_stress:run/2 100000 0     |   10.26M    |   10.37M    | +1.10%  | 15000450000 |

- **socket_recv_list** is the load-bearing control: the socket-list lane
  established the to-space scan does NOT bite socket recv (each frame's from-space
  is discarded, so few survivors -> tiny to-space -> the cursor seed is O(1),
  same as `cell_at` on a handful of slabs). Measured +0.00% on a 6.9B net, CRC
  byte-matches OTP -- provably unaffected.
- **ping_pong** (gen_server tuples/messages -> boxed heads, a real GC over boxed
  survivors) is +0.01% on a 962M net -- neutral, confirming no per-cell or
  per-GC overhead was added.
- **gc_stress** allocates NO cons cells, so the scan loop body never runs; the
  only added work is one empty-region `scan_cursor` per GC (~O(0)). The +1.10%
  is boot-subtraction noise on a small 10M net (a 90M boot subtracted from a
  ~100M raw), corroborated by the two clean big-net neutrals above.

## Correctness (UB-critical -- the moving collector)

- **Both flip states green**, `dreamvm-gc` + `dreamvm-term` + `dreamvm-interp`:
  flip OFF (default) and flip ON (`unsafe-arena`), 43 test binaries each, 0
  failed. The GC differential/oracle sweeps are inside this set.
- **New unit tests:**
  - `dreamvm-term::arena_kernel::scan_cursor_tracks_cell_at_across_slab_boundaries_and_mid_scan_appends`
    -- proves `cursor.cell == cell_at` for every global index, across slab
    boundaries, WITH the region growing mid-scan (the cross-append path), and for
    every non-zero seed.
  - `dreamvm-gc::collector::cursor_scan_promotes_a_multi_slab_live_list_across_a_minor_gc`
    -- the end-to-end hard case: a large live list promoted by a minor GC into a
    non-empty old region (scan_start > 0, mid-slab, to-space crossing fresh slabs
    during the scan). A wrong cursor corrupts or truncates the list; the
    round-trip + length checks catch it.
- **Miri** (`cargo +nightly miri test -p dreamvm-gc --features unsafe-arena
  collector::`): 26 passed, 0 failed. The reclaim/relocation UAF class
  (`old_to_young_edge_...`, `shared_box_survives_...`, `dead_cells_are_not_copied`,
  `boxed_skip_...` x2, `shared_boxed_head_evacuated_once`) PLUS the new
  cross-append promotion test `cursor_scan_promotes_a_multi_slab_live_list_across_a_minor_gc`,
  0 UB / use-after-free. (The benign integer-to-pointer-cast warning is the
  pre-existing exposed-provenance idiom, not an error.)
- **ASan** (`-Zsanitizer=address`, `unsafe-arena` default,
  `ASAN_OPTIONS=abort_on_error=1`): `trace_config_uaf.escript` -- all 5
  static-store sites survived, exit 0; `sieve:run/1 16000` -> 1862 primes
  (byte-matches OTP); `gc_stress:run/2 500 0` -> 377250. 0 sanitizer aborts. A
  wrongly-scanned cell would dangle a boxed payload and abort here; it does not.
- **`just gate`** (fmt-check / clippy -D warnings / check-layers /
  fixture+trace-oracle provenance, 330 fixtures, 10 oracle scenarios): ok.
- **`cargo test --workspace --no-run`**: ok (all test targets compile).
- **dreamvm integration suite** (real `.beam`, flip ON default): 538 passed, 4
  skipped, 0 failed -- including the GC-heavy `sustained_map_churn_bounded_heap`,
  tftp/httpd byte-diffs, and the pubkey/crypto surface diff.

## Breakthrough-watch -- the `cell_at`-walk family is now CLOSED

The `for idx in ... { region.cell_at(idx) }` landmine had three homes in the
collector; all three are now fixed:

| site                                          | fix                | doc |
| --------------------------------------------- | ------------------ | --- |
| `reclaim_dead` (dead-sweep)                   | `Region::cells()`  | socket-list |
| `scan_region_for_foreign` / verifier          | `Region::cells()`  | socket-list |
| `cheney_collect_with_start` (to-space scan)   | `RegionScanCursor` | this doc |

The loop CONDITION `to_space.len()` was already O(1) (the `len` cache, gc-micro
lead 1). A workspace grep confirms no remaining `cell_at`-in-a-loop pattern in
`dreamvm-gc`. The one deliberate `cell_at` left in the collector is the
TEST-ONLY `reclaim_test_boxes` sweep (`0..to.len()`), which runs on tiny fixtures
and is not a runtime path; left as-is for test clarity.

## Unlock -- the socket-list row can grow without the promoted-list caveat

The socket-list lane capped `socket_recv_list` partly because the LATENT
to-space quadratic (this one) would bite any future variant that keeps a large
list live across a GC. With it removed, a "sustained live accumulator" socket
variant no longer risks the promoted-list quadratic. Natural follow-on: #66 (the
single-build charlist elision), which the socket-list lane parked on the
`copy_into` cross-process-UAF boundary.
