# GC region retention/reuse (task #41): NO LEVER post-#30 -- do not build

Lane GC (wave-4b). Charter: the copying collector discards large young-gen
`Region`s each cycle and the allocator munmaps + re-faults fresh pages; retain
and reuse the slabs inside the collector to kill that churn. The lane was sized
off `allocator-experiment-2026-07-10.md`: sieve 16000 page faults 92,109 ->
58,802 (-36%) under mimalloc, matching -34% RSS / -32% instructions -- an
allocator-side retention of exactly the regions the collector kept discarding,
which in-collector retention was meant to capture allocator-agnostically and
stack with.

**Headline (breakthrough-watch, evidence-first): the lever is GONE.** The
92,109-fault sieve pressure was a PRE-#30 artifact -- the interpreter-path list
churn from the filter-shim deopt+demote cascade. #30 (filter cap raise, landed
`seam-native-resume-2026-07-10.md`) made sieve filter native-complete and
collapsed the whole workload from 4.09B -> 852M instructions AND, unmeasured
until now, its page faults from 92,109 -> ~5,000 and its peak RSS from 377 MiB
-> 38 MiB. On CURRENT main, the entire sieve 16000 *compute* adds only ~684
page faults over the ~4,524 boot floor, and slab alloc/free is ~0.9% of
self-time (glibc `malloc`+`cfree`, or `mi_*` under mimalloc). glibc already
recycles the 64 KiB slabs without re-faulting. **In-collector region retention
would capture ~1% at best on a workload that no longer churns; it is not worth
its RSS + UAF-diagnostic-gating + cross-crate-thread-local cost. NOT BUILT.**

**Second finding, hands to #42: the allocator win evaporated too.** The sieve
mimalloc win that justified "adopt-candidate" is gone post-#30: sieve 16000
mimalloc is now **-3.0% instructions / +4.5% RSS** (was -32.3% / -34.3%). mimalloc
now COSTS RSS on every measured row. This materially changes the #42 flip
calculus and must be re-baselined there (details + 2x2 below).

No code changed. This doc is the deliverable: the profile, the 2x2, the
design that the evidence shelved, and the honest GC leads that replace it.

## Method

- Binaries: two RELEASE builds of `-p dreamvm-cli` at the same commit
  (`agent-slot-2`, reset to current main), default features (`unsafe-arena
  unsafe-jit embedded-otp embedded-elixir`) -- one plain (glibc), one
  `--features alloc-mimalloc`. `RUSTUP_TOOLCHAIN=1.94.0`. Kept as distinct
  binaries (`dreamvm-default` / `dreamvm-mimalloc`) so a background rebuild
  cannot silently swap the measured path (it did once; caught and separated).
- Counters: `perf stat -e instructions:u,page-faults:u`, min of 5 interleaved
  runs. `instructions:u` is deterministic here (<0.1% across reps) and is the
  load-robust signal on a busy shared box.
- RSS: peak `ru_maxrss` (KiB) via `getrusage(RUSAGE_CHILDREN)`, max of 3 fresh
  children -- the same wait4 mechanism the allocator experiment used.
- Profiles: `perf record -F 7999 -e cycles:u` + `perf report --no-children`
  (self-time). sieve 30000 for sample density on the compute phase.
- Rows: `sieve 8000/12000/16000` (`sieve:run/1`) and `gen_server`
  (`ping_pong_bench:run/1`, N=10000 and the allocator-experiment's 100000).
  Sieve prime count 1862 at N=16000 (byte-matches OTP) on both binaries before
  timing.

## Baselines (current main, min of 5)

| row          | default ins   | page-faults | peak RSS (MiB) |
| ------------ | ------------: | ----------: | -------------: |
| boot (N=2)   |    90,762,419 |       4,522 |          ~36.0 |
| sieve 8000   |   345,089,404 |       4,823 |           37.1 |
| sieve 12000  |   559,617,241 |       5,026 |           37.6 |
| sieve 16000  |   842,168,285 |       5,004 |           37.7 |
| gen_server 10000  | 1,081,194,323 |    6,018 |           38.7 |
| gen_server 100000 | 9,731,400,620 |   17,641 |           78.6 |

sieve 16000 at 842M ins matches the post-#30 seam-doc figure (852M); this
baseline includes the #30 backstop, as the brief required.

## The page-fault lever is gone (boot-subtracted)

The premise number was 92,109 sieve-16000 page faults (allocator experiment,
pre-#30). Boot-subtracted on current main:

| row         | page-faults | over boot (4,522) |
| ----------- | ----------: | ----------------: |
| boot (N=2)  |       4,522 |                 0 |
| sieve 8000  |       4,823 |              ~300 |
| sieve 12000 |       5,026 |              ~500 |
| sieve 16000 |       5,004 |              ~480 |

The ENTIRE sieve 16000 compute -- building candidate lists up to 16000 cells
across thousands of minor GCs -- faults a few hundred pages over boot. A 64 KiB
slab spans 16 pages, so at most a few dozen slab first-touches happen across the
whole run: glibc is handing the freed 64 KiB blocks straight back (they are below
the 128 KiB mmap threshold, so they never munmap). There is no re-fault storm
left for in-collector retention to prevent. The 92,109 figure was the
interpreter-path list-comprehension churn the filter deopt+demote cascade
produced BEFORE #30 -- exactly the "re-baseline sieve after any GC-region-sizing
change" caveat the allocator experiment flagged as its lead #2.

## Profile attribution (default binary, sieve 30000, self-time)

```
16.44%  shim_filter_rem_ne_zero        (native filter; #30)
14.36%  Region::bump                   (the CONS hot path -- per-cell ptr::write + expose_provenance)
10.15%  tagged::view                   (term-model; #40)
 7.74%  reclaim_dead                   (dead-cell walk -- see lead 1)
 6.83%  Term::drop
 5.02%  cheney_collect_regions
 4.26%  evacuate_word
 3.50%  Term::clone
 1.88%  Region::len                    (O(slabs) sum in the Cheney hot loop -- see lead 2)
 1.64%  drain_pending
 ...
 0.66%  libc malloc     \  ALL heap alloc/free (every Rc box, Vec, slab) = ~0.86%.
 0.20%  libc cfree      /  Slab::with_capacity / memset does not appear at all.
```

`Region::bump`'s 14-17% is the per-cons allocation hot path (bump cursor +
`ptr::write` head/tail + `expose_provenance`), NOT region churn -- retention
does not touch a single instruction of it. The only retention-addressable cost
is `Slab::with_capacity` (roll-over malloc + nil-fill) and `Slab::drop`
(dealloc), which together are a fraction of the ~0.86% total allocator line and
never surface in the profile. Under mimalloc the picture is identical:
`mi_free` 0.56% + all `mi_*malloc*` ~0.6% = ~1.2%.

## The 2x2 allocator-interplay table (for #42)

Instructions (min of 5) / peak RSS (MiB, max of 3), default vs mimalloc:

| row          | ins default   | ins mimalloc  | ins d   | RSS default | RSS mimalloc | RSS d   |
| ------------ | ------------: | ------------: | ------: | ----------: | -----------: | ------: |
| sieve 8000   |   345,089,404 |   324,461,308 | -6.0%   |        37.1 |         39.1 | +5.4%   |
| sieve 12000  |   559,617,241 |   536,516,440 | -4.1%   |        37.6 |         39.4 | +4.8%   |
| sieve 16000  |   842,168,285 |   816,636,564 | **-3.0%** |      37.7 |         39.4 | **+4.5%** |
| gen_server 10000  | 1,081,194,323 | 1,032,454,028 | -4.5% |    38.7 |         46.2 | +19.4%  |
| gen_server 100000 | 9,731,400,620 | 9,445,163,702 | -2.9% |    78.6 |         89.4 | +13.7%  |

Page faults are ~flat between allocators on every row (sieve 16000: 5,004 vs
5,227; gen_server 100000: 17,641 vs 18,244). Contrast the pre-#30 allocator
experiment, which read sieve 16000 at mimalloc -32.3% ins / -34.3% RSS with a
92,109 -> 58,802 fault drop. **That entire headline was the pre-#30 sieve.**
Post-#30 the allocator is a uniform ~3-4% instruction win that costs 5-20% RSS --
the plain boxed-envelope-churn floor, the same magnitude as binary_parse
(-2.1%). The "retention makes the allocator redundant on this row (or vice
versa)" question the brief posed resolves cleanly: **neither has a real lever on
sieve anymore; #30 took the row off the table for both.**

Implication for #42: the "adopt mimalloc, it wins the sieve landslide" framing
is void. The remaining case is a flat ~3-4% ins across boxed-churn rows for a
uniform 5-20% RSS cost and a vendored C dependency (ADR 0021). That is a much
weaker adopt case and should be the basis for the #42 decision, not the pre-#30
sieve numbers. jemalloc's leaner-RSS profile likely matters more now that the
speed win shrank.

## The design the evidence shelved (kept for reference)

Had the lever been real, the sound design was resolved as follows. Recording it
so a future workload that reintroduces young-region churn does not re-derive it.

- **Mechanism.** A per-scheduler thread-local free-list of default-granularity
  (4096-cell / 64 KiB) `Slab`s, in `dreamvm-term` next to `CURRENT_ARENA`.
  `Region::bump`'s slab roll-over pops from it (reset `cursor=0`, no re-fill)
  instead of `Slab::with_capacity`; the GC-site region discards
  (`gc_minor_arena` / `gc_major_arena` `dead.bulk_reclaim()`) harvest slabs into
  it up to a cap instead of dropping. Tests with custom `slab_cells` and
  process-EXIT teardown (`Drop for Region`) stay on the plain path.
- **Zeroing: skip the re-zero, provably sound.** `Slab::bump` `ptr::write`s both
  head and tail for every cell it hands out, and `cell_at`/the Cheney cursor
  only read cells below `cursor`. A reused slab reset to `cursor=0` is therefore
  never read before it is written -- the nil-fill in `with_capacity` is "for
  tidiness" (its own comment) and is unnecessary for a pooled slab. This is the
  bulk of the (now absent) win. It is ALSO an independent micro-lead for FRESH
  slabs (allocate `MaybeUninit`, skip the memset) -- but at <0.5% and needing
  unsafe `MaybeUninit` gymnastics it is not worth it either.
- **Affinity: per-scheduler, lock-free.** A `Slab` is owned by exactly one
  region at a time and regions are process-local + stop-the-world, so a slab
  parked in a thread pool and reused by any process later on that thread is
  sound with no synchronization. Process migration is automatically handled (the
  pool is per-thread, not per-process). Global would need a lock for no benefit.
- **Bound: fixed cap + high-water decay.** A hard per-scheduler slab cap
  (derive from a workload's peak young-region slab count, not guessed), with the
  pool shrinking toward recent demand so a spike-then-idle scheduler releases
  slabs back to the allocator rather than pinning RSS.
- **Memory-stats honesty: satisfied by construction.** `erlang:memory` in DREAM
  (`dispatch/runtime_memory.rs`) is a LOGICAL model -- `processes` =
  `young_len()+old_len()` (live term slots) x word size, everything else
  best-effort or 0. Pooled-but-unowned slabs are invisible to it, exactly as
  OTP's allocator carrier cache is invisible to `erlang:memory(processes)`.
  Inflating any process's `young_len` for pooled slabs would be WRONG. The only
  honest surface for retained memory is RSS (`ru_maxrss`), reported in the 2x2.
- **UAF-diagnostic gating (the reason GC-site-only matters).** Retention must be
  OFF under `cfg(miri)` (Miri catches the arena-UAF class via the dealloc's
  provenance) and when `DREAMVM_GC_LEAK_POISON` is set (poison+leak must still
  free-and-poison). Because process-EXIT teardown stays on `Drop for Region`
  (plain dealloc), the `trace_config_uaf.escript` ASan rig -- which relies on
  process-exit freeing the setter's arena -- is unaffected regardless. The
  GC-cycle UAF class (old->young edge not rewritten) stays covered by the Miri
  `dreamvm-gc` suite + `DREAMVM_GC_VERIFY` (a pre-reclaim graph walk, unaffected
  by pooling). That coverage boundary is the real complexity retention would add.

## Leads observed (the honest GC levers, NOT region retention)

Profiled, evidence-backed, each its own sized follow-on:

1. **`reclaim_dead` boxed-head skip (~8% self-time on list workloads).** Post-#30
   `reclaim_dead` walks EVERY dead from-space cell, reconstituting head+tail as
   `Term`s and classifying them, purely to fire the drop hook / free boxed
   payloads. For a pure-list region (every head an immediate int, every tail
   cons/nil -- sieve, and most list-heavy code) the walk drops nothing: it is
   ~8% of pure overhead. A region that provably held no boxed head could skip the
   walk entirely. The catch: knowing that cheaply needs a per-region "saw a boxed
   head" flag set in `Region::bump`, and `bump` is the 14-17% hot path -- the
   flag's per-cons cost (one `TAG` compare) must be shown to cost less than the
   `reclaim_dead` saving. Its own lane with an A/B, not a drive-by.
2. **`Region::len` O(1) cache (~2% self-time).** `Region::len()` sums per-slab
   cursors, O(slabs). `cheney_collect_with_start` re-reads `to_space.len()` every
   scan iteration (the Cheney `alloc` cursor), making the scan O(cells x slabs).
   A running `total_len` on `Region`, incremented in `bump` (one add on the hot
   path) so `len()` is O(1), removes it. Low-risk, self-contained. The cleanest
   of the three.
3. **Fresh-slab no-zero (<0.5%).** `Slab::with_capacity`'s nil-fill is
   unnecessary (bump always writes before read); a `MaybeUninit` backing skips
   the memset on every fresh slab. Sound but sub-0.5% and needs unsafe -- record,
   do not chase.

The dominant sieve self-time (`Region::bump` 14-17%, `tagged::view` 10%,
`Term::drop`/`clone` ~10%) is CONS/REGION-path territory (the Region::len
cache + reclaim_dead leads in this doc), NOT atoms: lane IA verified
sieve's hot loop carries zero atoms and its cached-atom step moved the
row 0.0% (`immediate-atoms-2026-07-10.md` corrects this line's original
#40 attribution).

## Correctness / validation

No code changed, so there is nothing to gate: `just gate`, the dreamvm-gc/term
both-mode suites, the ASan/Miri matrix, and the release sieve stack test are all
unexercised-because-untouched. The measurement binaries produced the correct
sieve prime count (1862 at N=16000) and gen_server result on both allocator
variants before timing. If lead 1 or 2 is picked up, THAT lane carries the full
dreamvm-gc (both modes) + dreamvm-term (both modes) + Miri +
`trace_config_uaf.escript` ASan + `dets_probe` cross-thread + release sieve
stack matrix the brief specified -- the correctness surface is real for those
changes, it is just not reached by a measure-only negative result.

## What is not done / disposition

- **Region retention: NOT BUILT, and recommend CLOSING #41** for the current
  corpus. Re-open only if a workload reintroduces heavy young-region slab churn
  (a large-list, high-minor-GC-frequency shape #30 does not already flatten);
  the shelved design above is the starting point, and the sieve page-fault probe
  is the diagnostic that would signal the lever's return.
- **#42 (allocator flip): the sieve headline is void; re-baseline on the 2x2
  here.** The decision package must not cite the pre-#30 -32%/-34% sieve.
- **Leads 1-3: handed off**, not implemented (out of a retention lane's scope;
  #41 was "retention/reuse", and the evidence says that specific mechanism has
  no home). Lead 2 (`Region::len` cache) is the lowest-risk and could fold into
  any collector-touching lane.
