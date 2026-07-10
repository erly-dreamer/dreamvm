# counters / atomics per-op cost, 2026-07-10

Lane K. Target: the `counters:add` FAIL row (18.6x vs OTP) from
`docs/perf/runs/subsystem-baselines-2026-07-10.md` (task #35) -- a per-op COST
problem, not contention scaling (the ratio was identical at +S1 and +S4).

Fixed the counters per-op cost, then found the sibling `atomics` module shares
the shape and fixed it too. All numbers are boot-subtracted `instructions:u`,
REPEAT=5, 4 workers x 300000 ops on one shared index, DREAM default parking vs
OTP 29.0.1 `+S N +sbwt none`. `instructions:u` is the determinant (load-
insensitive); the box carried sibling load throughout, so `cycles:u` ratios are
noisy and not used for keep/reject.

Binary: `--release` `dreamvm-cli` (default features -> `unsafe-arena`, the
process-local-`Rc` boxed-term path). Baseline binary rebuilt from `main`
`ec63a693`; it reproduced the recorded baseline exactly (18.62x vs the doc's
18.63x), so the rig and box agree with the first-baseline run.

## Result (counters_add, 4x300000)

| stage                         | +S1 ins | +S1 ratio | +S4 ins | +S4 ratio |
|-------------------------------|---------|-----------|---------|-----------|
| baseline (`ec63a693`)         | 8.114B  | **18.62** | 8.116B  | **18.54** |
| + cache `ok`, drop AtomTable  | 5.393B  | 12.40     | 5.393B  | 12.32     |
| + relax atomics to `_nob`     | 5.393B  | 12.39     | 5.393B  | 12.20     |
| + small-int arg fast path     | 5.128B  | **11.77** | 5.128B  | **11.73** |

Net: **18.62x -> 11.77x** at +S1 (8.114B -> 5.128B ins, a 37% cut on the DREAM
side). The +S1 == +S4 identity persists at every stage -- the remaining gap is
still per-op cost, not contention.

Per-step deltas:

1. **Cache `ok` / drop the throwaway `AtomTable` (18.62 -> 12.40).** The old
   `atom()` helper built a fresh `dreamvm_atom_table::AtomTable` (16 sharded
   `RwLock`s + segmented arrays) and interned into it on EVERY call, then
   dropped the whole table -- ~16+ allocations + a hashmap insert per
   `counters:add`. On the 1.2M-return row that alone was ONE THIRD of the
   entire DREAM instruction count (2.72B ins). Replaced with a `OnceLock`-
   cached `erly_symbols::Atom` cloned per return (one `Arc<str>` bump + a
   process-local boxed-atom alloc), matching the `#[bif]` macro's `rust_panic`
   pattern. The single biggest lever on the row.
2. **Relax ordering to match OTP `_nob` (12.40 -> 12.39, ~0 on x86).** Correct-
   ness/portability, not an x86 instruction win -- see the citation below. On
   x86 `add` stays `LOCK XADD` regardless of ordering; the value is faithful
   semantics and weakly-ordered ISAs.
3. **Small-int arg fast path (12.39 -> 11.77).** `value_arg` / `incr_arg` /
   `decr_arg` routed every integer through `num_bigint::BigInt` (a heap `Vec`)
   even for a small immediate, so `add(Ref, 1, 1)` allocated + freed a `BigInt`
   for the increment on every call. Fast-path `ReprView::Int` returns the i64
   directly (small ints are i61-bounded). 265M ins (~5%).

## atomics (probe -> fix; shares the shape)

`atomics:*` is not a measured FAIL row, but a `bench_atomics` fixture
(committed nowhere; scratch) put it in the same class. `atomics:add` returned
`ok` via `atom_named` (a per-call `Atom::from_utf8` -> fresh `Arc<str>`), and
every op decoded its integer arg through `BigInt`. Applied the SAME two fixes
(cache `ok`, small-int fast path). Ordering intentionally left on SeqCst.

| op (4x300000)      | before (ratio / ins) | after (ratio / ins) |
|--------------------|----------------------|---------------------|
| atomics:add   +S1  | 16.14 / 5.490B       | **14.52** / 4.934B  |
| atomics:add   +S4  | 16.03 / 5.490B       | 14.44 / 4.934B      |
| atomics:add_get +S1| 14.37 / 5.163B       | **13.73** / 4.913B  |
| atomics:add_get +S4| 14.33 / 5.162B       | 13.62 / 4.913B      |

`add_get` returns an integer (no `ok`), so only the `BigInt` fast path applies
-- consistent with the ~5% that lever gave counters.

## OTP memory-ordering citation (why counters relaxes, atomics does not)

`erts/emulator/beam/erl_bif_counters.c` -- the `write_concurrency` backend:

- `erts_internal_counters_add_3`: `sum = incr + erts_atomic64_read_nob(ap);
  erts_atomic64_set_nob(ap, sum)`.
- `erts_internal_counters_get_2`: `acc += erts_atomic64_read_nob(ap)` summed
  over `ATOMICS_PER_COUNTER = erts_no_schedulers + 1` cells.
- `erts_internal_counters_put_3`: `read_nob` (over the per-scheduler cells) +
  `set_nob` on the base cell.

`_nob` = "no barrier": in `erts/emulator/beam/erl_threads.h`,
`erts_atomic64_read_nob` -> `ethr_atomic_read` (the base form, documented
"unspecified memory barrier semantics" in `erts/include/internal/
ethr_atomics.h`) = `Ordering::Relaxed`. Hence the docs' "counters are not fully
ordered." **DESIGN NOTE:** OTP's `add` is a plain relaxed read + relaxed write
(not even an atomic RMW) because each scheduler owns a PRIVATE cache-line cell
(`ui = ... * ATOMICS_PER_COUNTER + sched_ix`), so no other writer touches it.
DREAM backs a counter with ONE shared `AtomicI64`, so it MUST keep an atomic
`fetch_add` for lost-update safety -- only the ordering relaxes. The per-
scheduler sharding is the deferred contention lever (below).

`erts/emulator/beam/erl_bif_atomics.c` -- EVERY op uses the FULL-barrier `_mb`
form: `set_mb`, `read_mb`, `add_mb`, `add_read_mb`, `xchg_mb`, `cmpxchg_mb`.
So `atomics` IS fully ordered; DREAM's SeqCst is correct and was left alone.

## What remains (12x is still a FAIL) -- profile of the counters row

`perf record --call-graph fp` on the fixed binary (self%):

| symbol                              | self% | what |
|-------------------------------------|-------|------|
| `Term as Clone::clone`              | 23.6% | boxed-`ok` clone + BIF arg marshalling |
| `Term as Drop::drop`                | 21.4% | the matching frees (`Rc::drop_slow`)   |
| `Dispatcher::run_slot`              | 10.5% | interpreter dispatch loop              |
| `Dispatcher::dispatch_resolved_mfa` |  9.3% | BIF dispatch                           |
| `bif_counters_add_inner::{{closure}}`| 8.3% | the counter body (index/fetch_add/ok)  |

The remainder is structural, not counters-specific:

- **~45% is Term clone/drop churn**, dominated by the boxed-`ok` return.
  DREAM BOXES atoms (`Boxed::Atom`, ADR-0013 N3 deviation) where OTP uses an
  immediate atom word, so every `ok` return allocates and frees a heap box.
  Caching the `ok` *Term* (not just the `Atom`) is NOT the fix: a static-cached
  Term must be an ATOMIC `Arc` box (arc-A UAF class), which would force atomic
  refcounting on every clone/drop and add cross-thread contention at +S4 --
  against the arc-A process-local-`Rc` design. The real lever is **immediate
  atoms** (a term-model change), which would erase this across the whole BIF
  surface. Out of this lane's scope; logged as a NORTHSTAR-class lead.
- **~20% is the general BIF dispatch tax** (`run_slot` + `dispatch_resolved_mfa`
  over 1.2M calls). counters IS on the resolved/cached dispatch path (the
  `dispatch_resolved_mfa` symbol, not a per-call MFA lookup; the
  `dispatch_table` whitelist test confirms registration), so this is the
  general per-call interpreter/BIF-boundary cost, NOT a cheap routing miss --
  report, do not "fix" here.
- **write_concurrency sharding.** DREAM's single shared `AtomicI64` per counter
  contends where OTP's per-scheduler cells do not. Currently invisible (+S1 ==
  +S4), because per-op cost still dominates; it becomes the next lever only
  after the per-op floor drops further. Deferred.

## Fresh-atom audit (breakthrough watch)

- **Throwaway `AtomTable` in a hot BIF body: UNIQUE to counters** (now fixed).
  Every other `AtomTable::default()` in the tree is test/bench code or one-time
  setup (node/code-server init, config seed, JIT compile, native-callback
  substrate) -- none per-call. The 18x killer did not generalize.
- **Per-call `Atom::from_utf8` return-atom construction is pervasive** (a much
  cheaper class: one `Arc<str>` alloc + box per return, no table). Site counts
  in bif-crate `src/`: bif-erlang 242, crypto 125, file 90, maps 36, ssl 33,
  inet 22, lists 6, pg 4. Most are COLD (error / one-shot paths); the ones that
  matter are BIFs returning `ok`/status atoms in a tight loop. There is NO
  shared cached-atom helper anywhere in `dreamvm-term` / `erly-symbols` (only
  the `NON_VALUE` immediate). **Lead:** a workspace cached common-atom helper
  (`ok`/`error`/`true`/`false`/`undefined`) that all BIFs use, or immediate
  atoms (which subsumes it). A future lane, not this one.

## Correctness

counters unit (12) + `counters_bifs` (21) + `counters_oracle` differential (1)
+ `dispatch_table` whitelist (15), and the atomics unit + `erts_internal_bifs`
suites, all green after each step. Relaxing counters ordering does not weaken
the observable contract: the differential fixture joins all workers (each
replies, THEN the parent reads) so the final `get` has its happens-before, and
`fetch_add` is indivisible on any ordering (no lost updates). Every row is also
a mini-differential (`{Workers, PerWorker, Sum}` byte-matches OTP) and matched
at every stage.

## Commits (branch `agent-slot-4`, not pushed)

- cache the `ok` result atom, drop the throwaway `AtomTable` (counters)
- relax counter atomics to match OTP `_nob`
- decode small-int args without a `BigInt` (counters)
- cache `ok`, small-int arg fast path (atomics)
