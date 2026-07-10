# Term-build arena feasibility probes (task #59), 2026-07-11

Lane TA (design-first). The measured evidence that adjudicates the #59 fork:
does DREAM kill the per-node `boxed_alloc` with (A) a slab/pool recycler for the
`Rc<Boxed>` blocks, or (B) a bump-build ARENA that holds boxed payloads as flat
word arrays (OTP's `HAlloc` model) so the whole build is reclaimed in bulk?

The probes measure the CEILING of each candidate on the isolated boxed-build
cost, plus a direct real-row validation on the jiffy decode/encode churn. Design
conclusions live in `docs/design/term-build-arena.md`; this doc is the evidence.

## Headline

- **Ceiling of eliminating the per-node boxed alloc (probe 1): the current
  `Rc<Boxed>`-per-node build costs 3.11x the instructions of an OTP-style
  bump-word-array build.** Deterministic to the digit across rounds and linear in
  iters.
- **A pooling allocator alone captures ~86% of that ceiling (probe 2):** the same
  `Rc<Boxed>` build under tcmalloc is 1.30x the bump floor (glibc is 3.11x), i.e.
  swapping glibc for a pooling allocator removes 58% of the build instructions;
  the bump arena removes 68%. The arena's MARGINAL over the best pooling
  allocator is ~14% of the removable cost (~9.5% of the glibc build cost).
- **Direct real-row validation (probe 3): the jiffy 200-record encode+decode
  churn runs -16.7% (jemalloc) / -17.0% (tcmalloc) fewer instructions under a
  preloaded pooling allocator, ZERO code change.** This is the boxed-build
  residual being captured on the real row the task named -- by the allocator
  already wired behind a flag (`alloc-jemalloc` / `alloc-mimalloc`, task #27/#42),
  not by a new arena.

The fork verdict this evidence forces: **the pooling allocator is the boxed-build
residual's real answer (large, safe, already built); the bump-build arena's
marginal over it is low single digits on real rows and costs a Term-rep flag-day.
Ship the allocator (increment 1); defer the arena (option B) to a
measurement-gated NORTHSTAR Term-rep program.** See the design doc.

## Method

- Binary: `crates/dreamvm-term/examples/term_build_arena_probe.rs`, built
  `--release --features unsafe-arena` (the SHIPPED cons/boxed path: boxed payloads
  are `Rc<Boxed>` via `boxed_alloc`, the production allocation the four #59
  profiles attribute). `RUSTUP_TOOLCHAIN=1.94.0`. Target on the slot-2 on-disk
  dir.
- Counters: `perf stat -e instructions:u`, interleaved A/B, 5 rounds. `perf`
  works in-sandbox for `:u` counters. `instructions:u` is deterministic here
  (spread < 0.001% -- identical to the digit across rounds), so it is the
  determination; the pooling-allocator win is also a cycles/cache win the
  instruction count understates (the allocator experiment, #27, showed cyc moving
  with ins on these shapes).
- Answer-gate: both build modes fold a checksum off the built tree and print it;
  `a` and `b` MUST print the identical checksum (they build the same logical
  tree). Verified equal (`checksum=100000` at iters=100).
- Shape: a jiffy-ish document -- 200 "records", each a 5-tuple of a short binary
  key, integers, a short binary value, and a nested 3-tuple. Deliberately NO
  top-level cons spine (cons already bumps into the young `Region` in production;
  the fork is about BOXED nodes), so both modes hold the 200 roots in a plain
  `Vec` and only the boxed-node allocation is compared. Both modes pay the byte
  `Arc` for binaries identically, so the delta isolates the OUTER boxed-node cost
  the arena removes -- not the payload bytes (#58b's separate seam).

### The two build modes (faithful A/B)

- **mode `a` (RC -- production):** the real `Term::tuple` / `Term::binary` /
  `Term::int` constructors -> one `Rc<Boxed>` (`boxed_alloc`) per boxed node, and
  a per-node free (drop the `Vec<Term>` each iteration).
- **mode `b` (BUMP -- OTP `HAlloc` model):** boxed payloads built as flat word
  arrays into a single `Vec<u64>` process heap -- a tuple is one bump of
  `arity + 1` words (`erts_produce_heap`: `HEAP_TOP += need`), a binary is a
  2-word ProcBin header + the shared byte `Arc`. No per-node `Rc`, no per-node
  malloc; the whole heap is reclaimed by one `Vec::clear` (the bulk from-space
  discard a real arena does at GC / decode completion). OTP ref:
  `erts/emulator/beam/erl_vm.h:154` (`HAllocX`), `erl_message.h:163`
  (`erts_produce_heap`).

## Probe 1 -- the arena ceiling (isolated boxed build)

`instructions:u`, iters=20000, interleaved A/B, 5 rounds (all rounds identical to
6 significant figures):

| mode                     | instructions   | vs bump floor |
| ------------------------ | -------------: | ------------: |
| `a` -- `Rc<Boxed>` (today) | 12,496,600,285 | **3.11x**   |
| `b` -- bump word-array   |  4,017,737,293 | 1.00x (floor) |

Linear in iters (iters=40000 -> A 24,992,902,181 / B 8,035,177,921, ratio 3.110
identical), so per-iter build cost dominates -- no fixed-overhead confound, no
boot subtraction needed (the example does nothing but build + free).

**Reading:** eliminating the per-node boxed allocation entirely (the OTP bump
model) is a 3.11x reduction on the pure boxed-build cost. That is the absolute
ceiling of the #59 program -- the most any term-build change can remove from the
boxed-construction path.

## Probe 2 -- the pool-capturable fraction (same build, allocator swapped)

Mode `a` (the real `Rc<Boxed>` build) under three allocators via `LD_PRELOAD`
(the pool-ceiling proxy -- a pooling allocator recycles the fixed-size
`Rc<Boxed>` block through a thread-local free-list, the exact mechanism a
hand-rolled slab pool would use). `instructions:u`, iters=20000, 3 rounds:

| allocator            | instructions   | vs glibc | vs bump floor |
| -------------------- | -------------: | -------: | ------------: |
| glibc (today)        | 12,496,601,223 |     --   |     3.11x     |
| jemalloc             |  7,303,446,480 | **-41.6%** |   1.82x     |
| tcmalloc (minimal)   |  5,206,684,882 | **-58.3%** |   1.30x     |
| (bump floor, mode b) |  4,017,737,135 |    -67.8% |   1.00x     |

**Reading -- the decomposition that adjudicates the fork.** The boxed-build cost
splits into two independently-attackable layers:

1. **The malloc/free layer (~58% of the glibc build cost).** Pure allocator work;
   a pooling allocator (or an equivalent hand-rolled slab pool) removes it. This
   is the majority of the per-node cost -- glibc's small-block alloc+free
   dominates the `Rc` header write + `Boxed` move.
2. **The per-node `Rc`-structure layer (~9.5% of the glibc build cost; the gap
   from tcmalloc's 1.30x to the bump 1.00x).** The `Rc` strong/weak header, the
   `size_of::<Boxed>()` over-allocation (a 2-tuple allocs the full enum, not
   `arity+1` words), the per-node free vs one bulk clear, and the refcount init.
   Only the bump arena removes this.

So a pooling allocator captures **~86%** of the total removable build cost
`(3.11 - 1.30)/(3.11 - 1.00)`; the bump arena's marginal over the best pool is the
remaining **~14%**.

## Probe 3 -- real-row validation (jiffy encode+decode churn under the allocator)

`crates/dreamvm-bif-jiffy/examples/jiffy_churn.rs` (the #51 harness: the 200-record
EJSON doc, `bif_encode_inner` + `bif_decode_inner`, VM-boot-free), 2000 iters,
under the preloaded allocators. `instructions:u`, 3 rounds:

| allocator | instructions   | vs glibc |
| --------- | -------------: | -------: |
| glibc     | 10,914,066,235 |    --    |
| jemalloc  |  9,095,517,267 | **-16.7%** |
| tcmalloc  |  9,057,457,602 | **-17.0%** |

**Reading.** On the real jiffy row -- the biggest cross-row boxed-build lever the
#51 lane flagged (2.09x ins over OTP, over the 2.0x budget) -- a pooling allocator
alone removes ~17% of the instructions with ZERO code change. That would move
jiffy from 2.09x toward ~1.7x. The allocator is capturing exactly the
`boxed_alloc` + `malloc`/`free` residual (~27% of the decode loop) at its ~58%
capture rate: 0.58 x ~27% ~= 16%, matching the measured -17%. The arena's marginal
over this on the jiffy row is the ~9.5%-of-build structure layer x the build
fraction ~= low single digits.

## Cross-check against the prior allocator experiment (#27)

`docs/perf/runs/allocator-experiment-2026-07-10.md` measured the same allocator
swap on the process rows and found gen_server -3.2%, binary_parse -2.1%, ring
-3.4% (mostly boot floor). Those rows have a SMALL build fraction (gen_server's
malloc+drop was ~5% of the loop), so 0.58 x ~5% ~= 3% -- consistent. The jiffy row
is different only in DEGREE: it is build-DENSE (~27%), so the same allocator
captures ~17% there. The #27 lane did not measure jiffy; probe 3 fills that gap
and confirms the mechanism scales with build density.

The #27 lane declined the default flip on RSS grounds (mimalloc +5-12% RSS; the
sieve headline win later evaporated post-#30, `gc-region-retention` notes). That
RSS objection is the one thing the bump arena beats the allocator on -- bump +
bulk-discard is leaner than per-thread allocator arenas holding pages -- which is
the arena's genuine long-term justification over the allocator (see the design
doc), NOT the ~14% speed marginal.

## Probe hygiene

- The probe is an `examples/` binary in `dreamvm-term` (not a lib/production
  path); it is committed as the reproducible evidence, not shipped code. It builds
  clean under default features (boxed = `Box`-RAII) and `--features unsafe-arena`
  (boxed = `Rc<Boxed>`, the measured path).
- `jiffy_churn` is the pre-existing #51 harness, unmodified.
- Reproduce:
  ```
  cargo build --release --example term_build_arena_probe --features unsafe-arena
  perf stat -e instructions:u -- .../term_build_arena_probe a 20000   # Rc path
  perf stat -e instructions:u -- .../term_build_arena_probe b 20000   # bump floor
  LD_PRELOAD=/usr/lib/libtcmalloc_minimal.so.4 perf stat -e instructions:u -- \
    .../term_build_arena_probe a 20000                                # pool ceiling
  cargo build --release --example jiffy_churn -p dreamvm-bif-jiffy \
    --features dreamvm-term/unsafe-arena
  LD_PRELOAD=/usr/lib/libjemalloc.so.2 perf stat -e instructions:u -- \
    .../jiffy_churn 2000                                              # real-row
  ```
