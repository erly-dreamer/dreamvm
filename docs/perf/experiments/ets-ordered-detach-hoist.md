# ETS ordered next/prev detach-hoist: measured null

For affinity examples, set and export `WORK_CPU` to one allowed logical CPU
and `WORK_CPUS` to the required set of distinct cores, chosen from verified
local CPU topology. Keep work and orchestration cores separate.

An audit proposed hoisting `OrderedKey::detach(key)` out of the per-shard
`filter_map` closure in `dreamvm-ets`'s `next`/`prev` (the `ordered_set` arm of
`crates/dreamvm-ets/src/table.rs`), claiming "up to 16x". Re-implemented and
measured in isolation; it is a null.

## What the premise gets right and wrong

- Right: for a `{read_concurrency, true}` ordered_set the backend is
  `ShardedBTree` with a fixed 16 shards (`BTreeShards::COUNT = 16`), and
  `detach` is genuinely recomputed once per shard inside the closure. So the
  hoist trades 16 detaches for 1 detach plus 15 clones: a real change, worth
  measuring rather than dismissing.
- Wrong: the default ordered_set (no `read_concurrency`) is a single `BTree`
  (`maps().len() == 1`), so `detach` is already called exactly once and the
  hoist is provably zero there.
- The "16x" is a category error: it is the reduction in *detach count*
  (16 to 1), misread as a 16x op speedup. `detach` is ~1% of `next()`'s cost.

## Measurement

`perf stat -e instructions:u`, `taskset -c "$WORK_CPUS"`, quiet box, boot-floor
subtracted, 5 reps, median. Workload: `read_concurrency` ordered_set,
4000 rows over 16 shards, repeated first-to-last `next()` walks via the real
`EtsRegistry` (no mock).

| key shape | baseline (instructions) | hoisted | delta |
| --- | ---: | ---: | ---: |
| integer (6M `next()`) | 17.887 B | 17.713 B | -0.97% |
| compound 2-tuple (2M) | 14.437 B | 14.303 B | -0.92% |

Both land at ~1%, with overlapping distributions on the integer shape: inside
the noise floor, not a material win, and exactly zero on the default
single-`BTree` ordered_set.

## Why

`next()` on `ShardedBTree` is dominated by 16 `RwLock` read acquisitions plus
16 `BTreeMap` range descents (each `O(log n)` `OrderedKey` compares), a
min/max, and a final clone. `detach` is noise next to that, and for integer
keys `detach` is roughly equal to `OrderedKey::clone`, so the hoist barely
moves the total. Any real win on this path is in the lock and range-descent
structure, not the detach call. Ordered `next`/`prev` differential coverage
already exists at `crates/dreamvm-ets/tests/oracle.rs` (lines ~379/431/462) for
whoever eventually restructures it.
