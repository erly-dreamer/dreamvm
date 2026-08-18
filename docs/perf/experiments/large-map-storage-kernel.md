# Large-map storage kernel A/B

Status: measured, decision open; the `otp_hamt` kernel is 3x to 7x more
`instructions:u` than `imbl::HashMap` on every large-map mutation and on
iteration, so the L3 enumeration-order fix cannot ride on a straight kernel
migration as designed

## The named unresolved decision

Whether production `HamtMapStorage` can move off `imbl::HashMap` onto a
`Term`-keyed adapter over the in-tree `otp_hamt` kernel. That migration was
proposed as the vehicle for the L3 enumeration-order fix: it would give the
C1-selected kernel its first production consumer, replace the ascending-term
sort with the trie's routing order, and remove the `imbl` to `otp_hamt`
conversion from the later HAMT train's blast radius.

The stop condition was one `instructions:u` A/B of get, insert, update, and
iterate against `imbl`, with a material regression escalating rather than
silently taking a fallback.

## Result

Regression on every mutation and on iteration; a win only on point lookup in
maps small enough to stay shallow.

Host: AMD Ryzen AI MAX+ 395, 32 CPUs. Release build. Integer keys and values.
`perf stat -e instructions:u` per process, one process per cell, with an
empty-workload process (299,766 instructions) subtracted as the harness
baseline. Cells are `(size, rounds)`: `(100, 20000)`, `(10000, 200)`,
`(1000000, 2)`. Run-to-run variance was under 0.02%.

| operation | size | imbl `instructions:u` | otp_hamt `instructions:u` | ratio |
| --- | --- | --- | --- | --- |
| insert | 100 | 1,207,897,750 | 6,723,796,091 | 5.57x |
| insert | 10,000 | 1,343,845,565 | 9,997,690,493 | 7.44x |
| insert | 1,000,000 | 2,706,471,910 | 19,598,342,123 | 7.24x |
| get | 100 | 1,507,373,454 | 874,050,309 | 0.58x |
| get | 10,000 | 1,590,633,723 | 1,208,036,006 | 0.76x |
| get | 1,000,000 | 2,594,666,556 | 8,035,801,719 | 3.10x |
| update | 100 | 1,700,275,639 | 7,470,758,368 | 4.39x |
| update | 10,000 | 1,707,048,848 | 10,789,060,917 | 6.32x |
| update | 1,000,000 | 2,959,184,361 | 20,287,284,105 | 6.86x |
| iterate | 100 | 125,292,843 | 361,550,261 | 2.89x |
| iterate | 10,000 | 117,782,003 | 420,090,812 | 3.57x |
| iterate | 1,000,000 | 1,087,260,925 | 6,970,922,857 | 6.41x |
| remove | 100 | 1,386,618,202 | 5,520,200,333 | 3.98x |
| remove | 10,000 | 1,540,152,757 | 9,001,922,523 | 5.84x |
| remove | 1,000,000 | 2,824,742,056 | 19,092,938,920 | 6.76x |

Cache counters for two attributing cells:

| cell | metric | imbl | otp_hamt |
| --- | --- | --- | --- |
| get, 1,000,000 | cache-references:u | 58,409,007 | 249,780,267 |
| get, 1,000,000 | cache-misses:u | 22,615,182 | 79,922,903 |
| insert, 10,000 | cache-misses:u | 100,552 | 2,901,740 |

## Attribution

The routing hash is not the cost. Point lookup is 1.7x *cheaper* on the kernel
at 100 and 10K entries, which is the cell where hashing dominates. The
regression concentrates in three places:

1. **Mutation is transactional by construction.** The kernel prepares a whole
   path, checking every allocation with `try_reserve` and retaining a per-layer
   `Vec` so any failure rolls back with the caller's key and value intact.
   `imbl` path-copies in place. That fallibility is the property ADR 0049
   wanted from a heap kernel; on a map hot path it costs roughly 6x, and the
   29x cache-miss ratio at 10K inserts shows the extra buffers are real traffic
   rather than accounting.
2. **Iteration carries checkpoint machinery.** The kernel's iterator is a
   `CursorCore` that can serialise its position for a resumable `[Path | Map]`
   protocol. A plain forward walk pays for that.
3. **Depth and leaf indirection at scale.** The kernel is 16-way, 4 bits per
   level, matching ERTS; `imbl` is a 32-way CHAMP. At a million entries the
   kernel is a level deeper and each leaf is a separate `Arc<Entry>`, which the
   4.3x cache-reference ratio on the 1M lookup cell reflects.

Points 1 and 2 are design properties, not tuning gaps. Closing them means
either a non-transactional fast path beside the transactional one, or accepting
the cost.

## What this does not settle

The L3 defect is unaffected by this result and remains open. Ascending-term
enumeration order makes `ets_SUITE:make_lm_with_dollar/3` non-terminating,
because the helper doubles its map until the atom key `'$1'` sits between
integer keys and a sorted order never puts it there. The bounded ratchet in
`crates/dreamvm-term/tests/large_map_iteration_distribution.rs` reproduces that
deterministically and is `#[ignore]`d until the order changes.

The measured fallback named in the design call -- keep `imbl` and replace its
`RandomState` with a fixed deterministic hasher, then build the snapshot in
`imbl` trie order instead of sorting -- was deliberately not taken here. It
fixes L3 at S size but leaves a third order in play and forces a second
observable order change when the HAMT train later converges production maps
onto the kernel. That trade is the open decision this packet exists to inform.

## Reproducing

The harness is private to `dreamvm-term` behind the default-off
`map-kernel-ab` feature and has no runtime consumer.

```bash
cargo build --release -p dreamvm-term --features map-kernel-ab \
  --example map_kernel_ab
perf stat -e instructions:u \
  target/release/examples/map_kernel_ab <imbl|otp> <op> <size> <rounds>
```
