# Reduction cost model -- C BEAM parity for scheduling fidelity (K3)

## Status

Design + decision. Spec source: `docs/process/backlog.md`
"## GC + reduction model (K3 cluster)" + the K3 residuals in `docs/process/backlog.md` (## GC + reduction model). This doc decides the fidelity
target for DREAM's reduction charging and sequences the landable work.
No code changes accompany it; the chunks below are the implementation
arc.

The axis: DREAM's scheduling fairness and preemption fidelity depend on
charging reductions like C BEAM. Where DREAM under-charges (GC is free,
an O(n) BIF costs a flat 1-3), a process monopolises a scheduler longer
than it would in C BEAM. That is an *observable* BEAM-compat divergence
(fairness, starvation under load, and `process_info(reductions)`), not a
cosmetic one. This doc draws the line between observable must-fix and
internal latitude.

---

## 1. C BEAM's reduction model (cited)

### 1.1 The budget

`CONTEXT_REDS = 4000` -- `erts/emulator/beam/erl_vm.h:53`
(`/* Swap process out after this number */`). A process runs until its
per-slot reduction counter `c_p->fcalls` reaches zero (or below), then
the scheduler swaps it out. DREAM mirrors this exactly:
`LatencyPolicy::SLOT_BUDGET = 4000`
(`dreamvm-interp/src/lib.rs:928`), asserted equal to `CONTEXT_REDS` in
`slot_budget_matches_beam_context_reds`
(`dreamvm-interp/src/lib.rs:20527`). The budget is not the gap.

### 1.2 Per-instruction baseline

The emulator decrements `FCALLS` by 1 at every call/dispatch boundary
and checks `FCALLS <= 0` to yield. The BIF call instructions in
`erts/emulator/beam/emu/bif_instrs.tab` charge one reduction per BIF
call (`c_p->fcalls = FCALLS - 1; if (FCALLS <= 0) { ... }` at
`bif_instrs.tab:246-247`, `:351-352`). Guard tests and comparison
guards are not charged. DREAM matches this in `StandardCost::cost`
(`dreamvm-interp/src/lib.rs:805`): type-test and comparison guards
return 0, `LoopRec`/`LoopRecEnd`/`Deallocate` are special-cased to
match OTP's `-no_next`/`-no_prefetch` handling, everything else is 1.
**This baseline is faithful and is not the gap.**

### 1.3 BUMP_REDS / BUMP_ALL_REDS

`erts/emulator/beam/bif.h:71-83` (BEAMASM) and `:129-147` (emu):

```c
#define BUMP_REDS(p, gc) do { (p)->fcalls -= (gc); if ((p)->fcalls < 0) (p)->fcalls = 0; } while(0)
#define BUMP_ALL_REDS(p) do { (p)->fcalls = 0; } while(0)
```

A BIF charges *additional* reductions for proportional work via
`BUMP_REDS(p, n)`. When it cannot finish within the remaining budget it
calls `BUMP_ALL_REDS` (drives `fcalls` to 0), sets `freason = TRAP`,
and re-enters via `BIF_TRAP*` after a reschedule. This is the
trap-and-rebump pattern: a long-running BIF is charged for the slice it
did this slot, yields, and resumes next slot. DREAM's
`charge_reductions` (`dreamvm-interp/src/lib.rs:5042`) is the
`BUMP_REDS` analogue (`saturating_sub`).

### 1.4 Expensive BIFs charge proportional to size (cited)

- **`length/1`** -- `erts/emulator/beam/erl_bif_guard.c:270`
  (`erts_trapping_length_1`). Walks at most `ERTS_BIF_REDS_LEFT(p) * 16`
  cons cells per slot (`:280`); on completion `BUMP_REDS(p,
  (saved_max_iter - max_iter) / 16)` (`:311`) -- i.e. ~1 reduction per
  16 elements; on budget exhaustion `BUMP_ALL_REDS(p)` + `freason =
  TRAP` (`:300`) and `BIF_TRAP3(&erlang_length_export, ...)` (`:238`).
- **`++` / `append/2`** -- `erts/emulator/beam/erl_bif_lists.c`:
  `ELEMENTS_PER_RED = 32` (`:62`), budget `ELEMENTS_PER_RED *
  ERTS_BIF_REDS_LEFT(p)` (`:65`), `BUMP_REDS(p, count /
  ELEMENTS_PER_RED)` (`:75`); traps via `BIF_TRAP2` when it cannot
  finish (`:288`). `subtract`/`--` (`:595`), `member/2` (`:670`,
  `:769`) follow the same `*_PER_RED` + trap shape.
- **`setelement/3`** -- `bif.c:1701` `BUMP_REDS(BIF_P, reds)` where
  `reds` scales with the tuple size copied.
- **Bignum / integer ops** -- e.g. `bif.c:3288` `BUMP_REDS(c_p, digits
  / DIGITS_PER_RED)`.

The general rule (Efficiency Guide, "Advanced" -- reductions): a BIF
that does work proportional to input size charges reductions
proportional to that size, and traps if it would otherwise run past a
slot. A cheap BIF charges the baseline 1.

### 1.5 GC charges reductions proportional to live data (cited)

`erts/emulator/beam/erl_gc.c:219` `gc_cost`:

```c
static ERTS_INLINE int gc_cost(Uint gc_moved_live_words, Uint resize_moved_words) {
    Sint reds = gc_moved_live_words/10;
    reds += resize_moved_words/100;
    if (reds < 1) return 1;          /* minimum 1 */
    if (reds > INT_MAX) return INT_MAX;
    return (int) reds;
}
```

The collector returns this cost and the scheduler bumps it:
`erl_gc.c:962` `BUMP_REDS(p, reds)` after `garbage_collect(...)`;
`:1101` for hibernate; `:1354`/`:1539`/`:1928` for the resize/literal
paths. So GC is *not free* in C BEAM -- a process that allocates
garbage and triggers frequent collections is charged for the live data
each collection moves, which paces it against allocation-light
processes. **This is the single largest fidelity gap in DREAM (below).**

### 1.6 The trap-and-rebump pattern, summarised

Long-running BIF: do a bounded slice (budget * elements-per-red),
`BUMP_REDS` for the slice, and either return (finished) or
`BUMP_ALL_REDS` + `BIF_TRAP*` (reschedule, resume next slot). The net
effect is that no single BIF call can hold a scheduler past one slot's
worth of work, and the reduction count reflects total work done.

---

## 2. Audit -- where DREAM charges vs where it is free/flat

DREAM's machinery is mostly in place; the gaps are *which* costs are
wired, not the wiring mechanism.

### 2.1 Faithful today

- **Slot budget** -- `SLOT_BUDGET = 4000`
  (`dreamvm-interp/src/lib.rs:928`), pinned to `CONTEXT_REDS`.
- **Per-instruction baseline** -- `StandardCost::cost`
  (`:805`): guards 0, everything else 1, matching OTP. Charged in the
  dispatch loop at `dreamvm-interp/src/lib.rs:6380`
  (`fcalls = fcalls.saturating_sub(cost)`), yield-checked at `:6383`
  via `AtCallBoundary::should_yield` (`:876`).
- **Per-BIF flat cost** -- the `#[bif(cost = N)]` attribute, charged in
  the call arms (`op_call_ext` `:10686`, `op_call_ext_only` `:11559`,
  NIF intercept `:7199`) after policy scaling
  (`COST_MULTIPLIER_NUMERATOR/DENOMINATOR`). Cheap BIFs (cost 1) are
  faithful.
- **Slot reduction tally** -- the run loop folds `SLOT_BUDGET - fcalls`
  (clamped, carrying overshoot) into `Process::reductions`
  (`dreamvm-sched/src/run_loop/mod.rs:720-726`), surfaced by
  `process_info(reductions)`. The overshoot-carry is OTP-faithful (it
  mirrors `reds_used = CONTEXT_REDS - fcalls`), pinned by
  `boundary_op_overshoot_is_counted_in_reductions_r4`
  (`dreamvm-sched/src/lib.rs:2717`).
- **ETS scan family proportional charge** -- `op_call_ext` ETS arm
  charges `item_count_of(tid)` reductions for the `select`/`match`
  family (`dreamvm-interp/src/lib.rs:10938-10963`). This is the
  *precedent*: DREAM already does charge-proportional-to-work for one
  BIF family. (Note: it charges after the fact, no trap -- see 2.4.)
- **Higher-order BIF user-fun calls** -- the trap-and-resume path makes each
  user-fun call in `lists:sort/2`, `maps:merge_with/3`, etc. a normal
  reduction-counted dispatch step. Each `setup_closure_entry` charges 1
  (`dreamvm-ets/src/registry.rs:2072` for the EtsFold template) *and*
  the fun body dispatches under the normal per-instruction charge. This
  follows OTP's recursive yield behavior. The real-BEAM preemption and
  callback-park coverage lives in `crates/dreamvm/tests/ho_bif_preempt.rs`;
  the differential corpus lives in `ho_bif_oracle.rs`.
- **Old-code live-frame scans** -- `check_process_code` charges the process
  that performs the scan: one reduction for the module lookup, one for each
  instruction-pointer probe it reaches, and one per 32 logical stack words when
  it proceeds to the continuation stack. Self queries charge the caller;
  cross-process queries and purge fan-out charge the target at its system-task
  serve point. This
  follows `beam_bif_load.c::erts_check_process_code` / `check_process_code` and
  `erl_process.c::execute_sys_tasks`; no registry descriptor is consulted.
- **Runtime-state baseline-only intercepts** -- OTP 29's
  `list_to_{,existing_}atom`, C-backed `binary_to_{,existing_}atom/2`, direct
  `system_info/1` arms, `match_spec_test/3`, and synchronous `statistics/1`
  arms contain no `BUMP_REDS` or yield. DREAM therefore keeps only the
  instruction/call baseline for those paths. A result or input being a list is
  not evidence for a proportional charge. The Erlang
  `binary_to_{,existing_}atom/1` wrappers add two reductions over `/2` on their
  successful path; direct interception restores that fixed wrapper work.
- **DREAM native-metadata enumeration** -- `dreamvm:native_info/0` and its
  continuation form charge one reduction per process-table entry actually
  visited, scaled by the active scheduling policy. This is an additive API, so
  there is no C-BEAM number to imitate; the charge records DREAM's own scan.
  Point lookup charges the dangling-import and NIF-interception entries it
  copies into the result; a lookup with no such entries remains baseline-only.

### 2.2 Gap A (RESOLVED -- Chunk 1 below): GC charges zero reductions

Resolved by Chunk 1. The audit below describes the pre-fix state.

The slot-boundary GC at `dreamvm-sched/src/run_loop/mod.rs:1314` runs
`proc_heap.gc_minor_roots(&roots, Some(&hook))`, folds the result into
the node aggregate via `dreamvm_gc::record_gc(&stats)` (`:1320`), and
**never charges the process any reductions**. `GcStats`
(`dreamvm-gc/src/stats.rs:29`) carries `young_kept`, `young_dropped`,
`old_kept`, `old_dropped`, `elapsed` -- but no `reduction_cost`, and
nothing calls `charge_reductions` from the GC site.

Consequence: a process that allocates heavily and triggers frequent
collections pays nothing for the GC work, so it runs more
instructions-per-slot than C BEAM would allow. A GC-heavy process
out-competes a GC-light one for scheduler time -- a fairness divergence
observable via `process_info(reductions)` (DREAM's count is *lower*
than OTP's for the same workload) and under starvation load. This is
the K3 headline. The ignored oracle
`crates/dreamvm-gc/tests/gc_reduction_count_oracle.rs` already encodes
the OTP `gc_cost` formula (`otp_gc_cost`, `:63`) and the activation
contract (`GcStats` gains `reduction_cost`, scheduler deducts it).

### 2.3 Gap B (LANDED -- Chunk 2 below): flat cost on
size-proportional BIFs

The cost DSL supports `len(argN)` (`dreamvm-bif-macro/src/cost.rs:115`:
walks cons cells / counts binary bytes / falls back to 1) and the
arithmetic combinators (`Add`/`Sub`/`Mul`/`Div`, `:165-189`). **No
production BIF uses it.** A scan of every `#[bif(...)]` attribute shows
only fixed integer costs (338x `cost = 1`, 62x `cost = 5`, ...; zero
`len(argN)` uses). The size-proportional BIFs charge flat:

| BIF | DREAM cost (now) | OTP cost (29.0.1 source) | status |
|-----|-----------|----------|------------|
| `erlang:length/1` | `len(arg1)/16` | `n/16` + trap (`erl_bif_guard.c:311`) | **converted** |
| `erlang:++/2` | `len(arg1)/32` | `n/32` + trap (`erl_bif_lists.c:62,75`) | **converted** |
| `lists:append/2,1` | `len(arg1)/32` | `n/32` + trap (same) | **converted** |
| `erlang:list_to_binary/1` | `len(arg1)/8` | `~elements/8` + trap (`erl_iolist.c:76,251`) | **converted** |
| `erlang:binary_to_list/1` | `len(arg1)/256` | `bytes/256` + trap (`binary.c:182,218`) | **converted** |
| `erlang:setelement/3` | flat 1 | **flat 1 -- no `BUMP_REDS`** (`bif.c:2966`) | declined (OTP-flat) |
| `erlang:make_tuple/2,3` | flat 1 | **flat 1 -- no `BUMP_REDS`** (`bif.c:2996`) | declined (OTP-flat) |
| `erlang:binary_to_list/3` | flat 1 | range copy | declined (range; /1 covers the proportional case) |
| `crypto:hash` (large) | flat | **NIF, no `enif_consume_timeslice`** | declined (OTP-flat) |

The original spec table speculated `~size`/`~tuple_size`/proportional
for the bottom four; the OTP 29.0.1 source charges only the baseline 1
for those, so DREAM keeps them flat -- charging proportionally there
would *diverge* from C BEAM (BEAM-compat is non-negotiable, no
fabrication).

Consequence: `lists:append/2` over a 1e6-element list charges 3
reductions and never yields, monopolising the scheduler for the whole
concatenation -- C BEAM would charge ~31k reductions across ~8 slots
and interleave other processes. Same starvation/fairness divergence as
Gap A, plus a `process_info(reductions)` undercount. The DSL exists for
exactly this; it is unused.

### 2.4 Gap C (latitude / nice-to-have): proportional charge without trap

DREAM's two proportional charges (ETS scan, and the proposed Gap-B
fix via `len(argN)`) charge *after* the BIF runs to completion within
one Rust call -- they do not slice + trap the way OTP does
(`erl_bif_lists.c` budget + `BIF_TRAP2`). The reduction *count* ends up
correct (the process is debited the full proportional cost and yields
at the next boundary), but the BIF still runs to completion inside one
slot before yielding -- so a single 1e8-element `++` does the whole
allocation in one slot even though it then yields "owing" a large
negative `fcalls`.

Whether this is observable: the *scheduling* effect (the process yields
and is descheduled, other processes then run) is preserved because the
overshoot drives `fcalls` deeply negative and the next slot is skipped
proportionally (`reds_used` carry, 2.1). The *latency* effect (one
giant uninterruptible native allocation) is real but is an internal
implementation property, not a documented BEAM contract -- and bounded
by the per-process `max_heap_size` cap. **Decision: charge-after-the-
fact is acceptable for v0.6; true slice+trap is latitude, triggered
only if a real workload shows a single BIF call causing an observable
latency spike.** (The HO-BIF user-fun BIFs already slice+trap because
they *must* -- a parking closure cannot run synchronously; the pure
native size-proportional BIFs have no such forcing function.)

### 2.5 Gap D (must-fix, separately tracked): JIT charges zero reductions

The backlog flags "JIT reduction accounting (Tier 1) -- currently 0
reductions = JIT can spin infinitely. IN, not CONTINGENT"
(`docs/process/backlog.md:1352`). A JIT-compiled function that does not
return to the interpreter loop never decrements `fcalls`, so a tight
JIT loop monopolises the scheduler indefinitely -- the most severe
fairness divergence of all (unbounded, not just proportional). This is
owned by JIT scope but is the same axis; this doc records it as a
must-fix and defers the mechanism to the JIT crate's plan.

### 2.6 Term-build costs

OTP does not charge a separate reduction for ordinary term
construction (a cons / tuple build is part of the instruction that
emits it, already covered by the per-instruction baseline). The
proportional charges are on the *bulk* builders (`make_tuple`,
`list_to_binary`, `++`) -- those are Gap B, not a separate term-build
axis. **No additional term-build charging is needed beyond Gap B.**

---

## 3. Decision -- the fidelity target

### 3.1 What `process_info(reductions)` guarantees

The OTP docs (`erts/preloaded/src/erlang.erl:8620`) define
`{reductions, Number}` as "the number of reductions executed by the
process" -- **no exactness or cross-version-stability guarantee.** The
exact integer is explicitly an implementation detail: OTP's own count
changed across releases (e.g. the BIF-reds-per-element divisors, the
`CONTEXT_REDS` value pre-19.2). Tooling (`observer`, `etop`,
`recon`) treats reductions as a *relative* load signal -- "which
process is busy" -- not an absolute contract.

### 3.2 The target: match yielding *behaviour*, not exact integers

**DREAM matches C BEAM's scheduling behaviour, not C BEAM's exact
reduction integers.** Concretely:

1. **Ordering / fairness must match (observable, must-fix).** Given two
   processes, the one doing more real work (instructions, BIF size-work,
   GC) must yield more often and accumulate more reductions, in the same
   *order* C BEAM produces. A process must not monopolise a scheduler
   for unboundedly longer than C BEAM would. This is the BEAM-compat
   obligation; it covers Gaps A, B, D.
2. **`process_info(reductions)` must be within tolerance, not exact
   (observable but bounded).** DREAM's count must be the same order of
   magnitude and monotone with work, so that load-balancing /
   monitoring tools behave the same. The existing accounting oracle
   (`dreamvm-sched/tests/gc_accounting_oracle.rs`) already codifies
   this: it asserts a *lower bound* and monotonicity, citing OTP's
   ~176000 as a reference rather than an equality target
   (`:201-210`). We adopt that as the standard: differential tests
   assert DREAM's count is within a tolerance band of OTP's (decided
   per-fixture; start at "same order of magnitude, monotone, and
   yields >= ceil(work/budget) - 1 times"), never exact equality.
3. **Exact per-BIF integers are internal latitude.** DREAM need not
   reproduce OTP's `n/16` (length) or `n/32` (append) divisors exactly.
   It needs a proportional charge with the *same growth* so the yield
   count tracks. We will adopt OTP's divisors where they are cited
   (free fidelity, and keeps the tolerance band tight) but a deviation
   in the constant is not a bug.

Rationale against tighter (exact-integer) fidelity: exact matching
would require reproducing every `BUMP_REDS` call site in OTP's C BIFs,
many of which charge for internal bookkeeping DREAM does not perform
(and DREAM's per-instruction lowering differs from OTP's opcode fusion,
so the baselines already diverge by small constants -- see the
`call_ext_last` -> `Deallocate + CallExtOnly` note at
`dreamvm-interp/src/lib.rs:845-858`). Chasing exact integers is a
treadmill against an undocumented, version-unstable number; it buys no
observable compat and violates the simplicity discipline. The yielding
behaviour is what BEAM programs and tools actually observe.

### 3.3 The model DREAM adopts

- **GC (Gap A):** `GcStats` gains `reduction_cost: usize`, computed by
  the collector as `gc_cost(live_words, resize_words)` using OTP's
  exact formula (`young_kept + old_kept` -> `gc_moved_live_words`;
  `resize_moved_words = 0` for the common minor/major path, the
  resize-adjust path supplies `final_size` per `erl_gc.c:1539`). The
  scheduler GC site charges it via `charge_reductions(reduction_cost)`
  after the collection, scaled by the policy multiplier like every
  other charge. This un-ignores `gc_reduction_count_oracle.rs` and
  tightens `gc_accounting_oracle.rs`.
- **Size-proportional BIFs (Gap B):** convert the flat-cost
  size-proportional BIFs to `#[bif(cost = "len(argN) / D")]` using the
  DSL, with `D` matching OTP's divisor where cited (length -> 16,
  append/`++` -> 32) and a sensible default (e.g. 16) elsewhere. The
  charge happens via the existing post-dispatch `charge_reductions` in
  the call arms -- no trap (Gap C decision). For BIFs whose size is a
  tuple/binary byte count rather than list length, extend the cost
  DSL's `len` to cover tuple arity if not already (it counts binary
  bytes and cons cells today; tuple arity is the one missing shape).
- **No-trap proportional (Gap C):** accepted as-is for v0.6. Revisit
  only on an observed latency spike.
- **JIT (Gap D):** deferred to JIT scope; tracked as must-fix there.

---

## 4. Ordered, landable chunks (with gates)

Each chunk is one cohesive commit, `just gate` then `just preflight`
before it lands. Differential gates cite the pinned OTP per ADR 0008.

### Chunk 1 -- GC reduction charging (Gap A, the headline) -- LANDED

Landed `feat(gc,sched): charge GC work to the process reduction budget
(K3 Gap A)`.

What shipped:

- **`dreamvm-gc`**: a free `gc_cost(live_words, resize_words) -> usize`
  helper (`stats.rs`) reproduces `erl_gc.c:219-230` exactly
  (`max(1, live/10 + resize/100)`). `GcStats::reduction_cost()` returns
  `gc_cost(total_kept, 0)` -- the live-word count is the DREAM analogue
  of OTP's post-GC `size_after` (the value OTP passes at the minor
  return `erl_gc.c:1539` and major return `:1928`). `resize_words` is 0:
  DREAM's collector reclaims into a fresh region rather than running
  OTP's separate `grow_new_heap`/`adjust_after_fullsweep` resize-move,
  so there is no distinct resize-word count to charge. This is faithful
  in OTP's proportionality -- the resize term is at most `size_after/100`
  and never changes the dominant `size_after/10` component (e.g.
  `gc_cost(50, 50) == gc_cost(50, 0) == 5`). `reduction_cost()` is a
  method, not a stored field: the cost is purely derived from the kept
  counts, so denormalising it into a field would only add a sync hazard
  across the collector's construction sites. Both collectors (default
  snapshot, `unsafe-arena` Cheney) report `young_kept`/`old_kept`, so
  each is charged its own faithful live-word count with no extra wiring.
- **`dreamvm-sched`**: at the slot-boundary GC site (`run_loop/mod.rs`,
  the `gc_minor_roots` call), after `record_gc(&stats)`, the collection
  cost is carried out of the GC closure (which borrows `proc.heap`) via
  a `Cell` and added to `proc.reductions` once that borrow releases,
  scaled by the policy cost multiplier (1:1 under `LatencyPolicy`).

  **Why `proc.reductions` and not `fcalls`.** DREAM runs the GC at the
  *end* of the slot -- after the slot's per-instruction `spent`
  (`SLOT_BUDGET - fcalls`) has already folded into `proc.reductions`,
  and before the next slot resets `fcalls` to `SLOT_BUDGET`. Charging
  `fcalls` at that point would be discarded by the reset, so the
  faithful charge is added directly to the per-process reduction tally.
  This matches OTP's `BUMP_REDS(p, gc_cost(...))` (`erl_gc.c:962`) in
  the observable that survives: the GC-heavy process's reduction count
  reflects the collection work, pacing it against allocation-light
  processes and matching the proportionality `process_info(reductions)`
  observers expect. (OTP charges within the current quantum because its
  GC runs mid-slot on heap exhaustion; DREAM's slot-boundary collector
  has already yielded, so the accounting carry is the equivalent effect.
  A true mid-slot `fcalls` debit would require moving the collector off
  the slot boundary -- out of Gap A scope, and not observably different
  for the fairness/monitoring contract.)
- **Gates (landed):**
  - `crates/dreamvm-gc/tests/gc_reduction_count_oracle.rs` un-ignored:
    all five `#[ignore]` removed and the `TODO(K3)` asserts activated to
    `assert_eq!(stats.reduction_cost(), expected)`. The minor cases pin
    cost 1 / 1 / 10 for 0 / 10 / 100 kept; the major cases pin 1 / 5 for
    0 / 50 kept. A new `reduction_cost_is_proportional_to_live_heap`
    drives the real collector across 10/100/250/500 kept and asserts the
    charge equals `gc_cost(n, 0)` and is strictly monotone in live data.
    All pass under both the default and `unsafe-arena` builds.
  - `crates/dreamvm-sched/tests/gc_accounting_oracle.rs` retained its
    conservative `delta >= 500` lower bound and its stale K3-blocked
    notes updated to reflect the landed charge. The bound was *not*
    raised toward OTP's ~176000: the `gc_stress(500)` workload is a
    tail-recursive accumulator that keeps only a handful of live terms
    per GC, so the GC charge contribution is small relative to the
    instruction baseline (measured delta ~4500), and DREAM's
    per-instruction lowering granularity differs from OTP's by design
    (3.2 -- match yielding behaviour, not exact integers). Chasing
    176000 would be chasing an undocumented, version-unstable, granularity-
    dependent number. The proportional GC charge is pinned directly at
    the collector level in `gc_reduction_count_oracle.rs` instead, which
    is the cheap, stable, exact-formula gate.

Residual (not Gap A): the hibernate GC path was tracked separately; see
Chunk 1 Residual below for the follow-on that closed it.

### Chunk 1 Residual -- Hibernate GC reduction charging -- LANDED

Landed `feat(gc,sched): charge hibernate full-sweep GC to process reductions
(K3 Gap A residual)`.

What shipped:

- **`dreamvm-gc/src/stats.rs`**: `GcStats::hibernate_reduction_cost()` added.
  OTP `erts_garbage_collect_hibernate` (`erl_gc.c:1094-1101`) returns
  `gc_cost(final_size, final_size)` where `final_size` is the compacted
  live-heap size after the full sweep -- double-charging both arguments
  to reflect the live-word traversal AND the exact-size copy OTP performs.
  DREAM's analogue of `final_size` is `total_kept` (the terms that survived
  both young and old generations). `hibernate_reduction_cost()` returns
  `gc_cost(total_kept, total_kept)` -- i.e. `total_kept/10 + total_kept/100`,
  floored at 1.

- **`dreamvm-gc/src/heap.rs`**: `hibernate` and `hibernate_roots` now return
  `GcStats` (previously `()`), forwarding the `GcStats` produced by
  `gc_major_refs` / `gc_major_arena`. The shrink of `old_limit` follows the
  GC as before.

- **`dreamvm-sched/src/run_loop/mod.rs`**: both the `unsafe-arena`
  (`hibernate_roots`) and snapshot (`hibernate`) call sites now capture the
  returned `GcStats`, call `hibernate_reduction_cost()`, and add the scaled
  cost to `proc.reductions` with the same `COST_MULTIPLIER` pattern as the
  slot-boundary minor GC (K3 Gap A).

- **`dreamvm-process/src/signals.rs`**: `SignalDispatch::hibernate` (used by
  the BIF dispatch path and table-level tests) also captures the returned
  `GcStats` and charges `process.reductions.saturating_add(hib_reds)`.

Gates (all green):

- `heap::tests::hibernate_reduction_cost_is_proportional_to_live_heap`: 100
  live terms promoted to old, 10 dead terms allocated, hibernate called; asserts
  `stats.total_kept() == 100` and `stats.hibernate_reduction_cost() == gc_cost(100, 100)`.
  Verifies the formula at the collector level without a scheduler harness.
- All pre-existing hibernate tests pass unchanged (the signature change from `()`
  to `GcStats` has no observable effect on the test assertions).
- `just gate` green.

OTP citation: `erl_gc.c:1094` `return gc_cost(final_size, final_size)`;
`erl_gc.c:1100-1101` `int reds = garbage_collect_hibernate(p, 1); BUMP_REDS(p, reds)`.

### Chunk 1 Residual 2 -- Allocation-pressure GC trigger (K3) -- LANDED

Landed `feat(gc,sched,interp): allocation-pressure mid-slot GC trigger (K3)`.

The gap Chunk 1 named but left out of Gap A scope (see the note at the end
of "Chunk 1": *"OTP charges within the current quantum because its GC runs
mid-slot on heap exhaustion ... A true mid-slot debit would require moving
the collector off the slot boundary"*). C BEAM runs `erts_garbage_collect`
immediately when a heap allocation would overflow the young generation --
the `test_heap`/`HAlloc` path against `HEAP_LIMIT(p)`
(`erts/emulator/beam/erl_gc.c::erts_garbage_collect`, driven by
`beam_common.c`'s heap-need check) -- not only at the reduction-yield point.

DREAM previously collected ONLY at the slot boundary. Under the default
copying collector (`unsafe-arena`), `cons_alloc` bumps the running process's
young `Region` on every cons mid-slot with no bound, so a process that
builds a large list/binary within one slot grows its young region unbounded
until the slot yields on the reduction budget (`CONTEXT_REDS = 4000` cells
== ~17x the 233-word young default), overshooting the heap limit before any
collection.

What shipped -- an ADDITIONAL trigger; the slot-boundary GC is unchanged:

- **`dreamvm-term`** (`arena.rs`): a per-thread allocation-pressure soft cap
  alongside the `current_arena` seam. `set_young_alloc_cap(cap)` publishes
  the running process's `young_limit` (and resets a per-slot bump count +
  the pressure flag); `account_young_alloc()` -- called from `cons_alloc`'s
  arena branch on every in-slot cons (O(1): one counter increment + compare,
  no region walk) -- trips a thread-local `ALLOC_PRESSURE` flag once the
  count reaches the cap; `young_alloc_pressure()` reads it. Gated to the
  arena cons path (`unsafe-arena`); the snapshot/box builds never bump the
  arena, so the counter never advances there.
- **`dreamvm-gc`** (`lib.rs`): `arm_alloc_pressure_cap(young_limit)` and
  `young_alloc_pressure()` wrappers (the GC-facing surface, like
  `install_arena`/`exit_arena`); `exit_arena` also clears the cap. The
  threshold lives where `young_limit` lives.
- **`dreamvm-interp`** (the dispatch loop, ~`lib.rs:6708`): the
  reduction-boundary yield check becomes
  `should_yield(fcalls) || young_alloc_pressure()`. A pressure trip forces
  an early yield through the SAME path as a reduction-exhaustion yield
  (`dispatch_module` saved, `Yielded` returned), so the scheduler's
  slot-boundary GC fires immediately with a sound rootset and bounds the
  young gen. The poll is a single `Cell::get`; under the snapshot collector
  it is always false, so the default build pays one always-false branch per
  reduction boundary.
- **`dreamvm-sched`** (`run_loop/mod.rs`): arms the cap at context-IN
  (next to `install_arena`) with `proc.heap.young_limit()`, and re-arms it
  after the slot-boundary GC (the collection reset the young region and may
  have grown the limit), so the next slot counts from zero against the
  current limit.

**How it composes with the slot-boundary GC + the Gap A reduction charge.**
The trigger does NOT move where `gc_minor` runs; it only forces the slot to
end early so the EXISTING slot-boundary collection fires under pressure.
That collection charges its `GcStats::reduction_cost()` (Gap A) exactly as a
budget-exhaustion one does -- so a mid-slot pressure GC is accounted with no
new wiring. This is the DREAM analogue of OTP's mid-quantum
`BUMP_REDS(p, gc_cost(...))` after a heap-overflow GC, achieved without
moving the collector off the slot boundary.

**Domain + limits (honest scope).** The trigger bounds *bytecode* cons
allocation (e.g. a `PutList` loop). It cannot interrupt a single
mega-allocating BIF (`lists:seq/2` builds its whole list atomically before
returning) -- that mirrors OTP, where the BIF's own `HAlloc` is the only
in-BIF GC point; a per-BIF allocation budget is a separate concern. With
`PutList` costing one reduction per cell, the trigger is decisive precisely
while the young heap is small relative to the slot's allocation rate (it
collects at `young_len ~= young_limit` instead of overshooting to ~2x);
once `young_limit` grows past the slot's allocation, the reduction-budget
yield bounds the slot first, exactly as in OTP.

**Gates (all green):**

- `crates/dreamvm-gc/tests/alloc_pressure_trigger.rs` -- the load-bearing
  proof. Under `unsafe-arena`: building cons cells into a real
  `ProcessHeap`'s young region past the armed cap trips the flag at-or-just-
  past the cap (asserts `tripped_at` in `[CAP, CAP+2]`), the young region
  held the in-slot allocations, the bounding GC keeps every element alive,
  and re-arming over the fresh region clears the flag. Under
  `--no-default-features` (snapshot): a separate test asserts the flag NEVER
  trips (cons does not bump the arena there). Verified failing-test-first:
  disabling the trip makes the arena test panic at "pressure must trip".
- `crates/dreamvm-sched/tests/alloc_pressure_oracle.rs` -- full-VM
  composition over the real `alloc_pressure_probe.beam` fixture (OTP 29.0.1):
  building a 20000-cell list in one tail-recursive burst survives the
  mid-build collections intact (no truncation/corruption -- GC stays
  transparent) and drives collections during the build. Explicitly a
  composition guard, not the trigger proof (the minor_gcs delta is the same
  with the trigger on or off because `PutList` is 1 reduction/cell; the
  trigger's distinct effect is on peak young occupancy, pinned by the unit
  test above).
- `just gate` green; `cargo test -p dreamvm-gc -p dreamvm-sched` green
  (default flip-ON); `cargo test -p dreamvm-gc --no-default-features` green.

OTP citation: `erts/emulator/beam/erl_gc.c::erts_garbage_collect` (the
GC-on-heap-overflow entry) + `erts/emulator/beam/beam_common.c` `test_heap`
need-check against `HEAP_LIMIT(p)`.

### Chunk 1 Residual 2b -- GC `need` parameter (K3) -- RESOLVED

The `need` residual Residual 2 deferred (Open question #4: exact "GC enough
to fit N words" sizing). Investigated and resolved: a `need` parameter as
OTP shapes it has **no failure analogue in DREAM**, because DREAM has no
flat word-addressable young heap.

In C BEAM the young heap is one contiguous `Eterm[]` (`HEAP_START ..
HEAP_LIMIT`), so a `test_heap N` must guarantee `N` *contiguous* unused
words after GC or the allocation overruns the buffer. OTP threads `need`
into `erts_garbage_collect(Process*, Uint need, ...)` and, after the sweep,
sizes the new heap to `next_heap_size(p, MAX(size_before, need), 0)` (minor,
`erl_gc.c:1462`) / `adjust_after_fullsweep`'s `need_after = htop - heap +
need + stack + S_RESERVED` (`erl_gc.c:2042`), growing if the post-sweep free
space is short, with the postcondition `ASSERT(need <= HEAP_LIMIT(p) -
HEAP_TOP(p))` (`erl_gc.c:930`).

DREAM has nothing to assert against: there is no single free-word count an
allocation draws from.

- **Cons cells** bump a slab-list arena (`Region::bump`,
  `dreamvm-term/arena_kernel.rs`) that rolls a fresh `Slab` on demand when
  the current one is full. It NEVER fails for want of space, so an
  arbitrarily long list spine (`lists:seq(1, 100000)`) allocates
  successfully regardless of the young limit. Under the snapshot collector
  the young gen is a `Vec<Term>` that grows geometrically -- same property.
- **Boxed terms** (tuple, binary, bignum) are each a single owned
  `Box`/`Vec` (`Term::tuple` -> `Boxed::Tuple(Vec<Term>)`), one allocation
  that owns its storage. None draws from a shared contiguous region, so a
  large `<<binary>>` or big tuple built atomically cannot fail for want of
  contiguous heap.
- **`test_heap`** is a no-op in DREAM's interpreter (`op_test_heap` records
  the `live` hint and advances; no pre-reservation), precisely because there
  is no flat heap to pre-reserve into.

The one genuine gap the investigation surfaced: the **post-GC limit growth**
stepped a single OTP table entry (an `if young_before >= young_limit {
grow() }`) even when one slot's live set jumped several entries (a 1000-cell
survivor set with a 233-word limit landed at 376, not 1598). That diverges
from OTP, which snaps the limit to fit the whole live set in one shot
(`process_info(heap_size)` would lag). Fixed by `grow_to_fit(current, need)`
(`heap.rs`): snap to the smallest table entry strictly greater than `need`
(the OTP `next_heap_size(MAX(size_before, need), 0)` shape), applied at every
minor + major grow site, both builds. The strict-greater keeps headroom
since the limit is also the GC trigger.

**Gates (all green):**

- `gc_minor_grows_to_fit_oversized_live_set` (snapshot) +
  `gc_minor_arena_grows_to_fit_oversized_live_set` (arena): a 1000-cell
  single-slot allocation succeeds, survives GC structurally intact, and the
  young + old limits snap to fit the live set (not a single step). Verified
  failing-test-first (reverting `grow_to_fit` -> `grow` panics at
  "young_limit (376) must snap ... not step once").
- `grow_to_fit_snaps_to_the_need_in_one_step`: the helper's boundaries
  (1000 -> 1598, exact-entry steps once for headroom, monotonic).
- `cargo test -p dreamvm-gc` green (default), `--features unsafe-arena`
  green, `--no-default-features` green; `just gate` green.

OTP citation: `erts/emulator/beam/erl_gc.c` -- `erts_garbage_collect`
`need` postcondition (`:930`), minor sizing `next_heap_size(p,
MAX(size_before, need), 0)` (`:1462`), `adjust_after_fullsweep` `need_after`
(`:2042`).

### Chunk 2 -- Size-proportional BIF costs (Gap B) -- LANDED

Landed `feat(interp): size-proportional BIF reduction costs (K3 Gap B)`.

What shipped:

- **Cost DSL `len(argN)` now counts tuple arity** (`ReprView::Tuple`
  arm in `dreamvm-bif-macro/src/cost.rs`), alongside the existing
  cons-cell + binary-byte shapes. Also fixed a latent `Div` lowering
  bug: `(#l) / d` where `#l` is a block (the `len` `{ match }`) was
  parsed as a block-statement + stray `/`; lowered to
  `(#l).checked_div(#r).unwrap_or(0)` like the `saturating_*`
  siblings. The `non_process.rs` compile-pass test now covers the
  `len(argN) / D` shape end to end.
- **Dynamic costs flow into the production dispatch path.** The old
  `to_static_cost_token` folded a DSL cost to `0u32` in the
  `inventory::submit!` `cost` field, so the interp hot path (which
  reads the *static* `BifEntryView::cost`) charged nothing for a
  `len(argN)` BIF. New: `BifRegistration` (and `ExtBifEntry`,
  `BifEntryView`) carry `cost_fn: Option<BifCostFn>`
  (`fn(&[Term]) -> u32`); the `#[bif]` macro emits a `<name>_cost_slice`
  adapter and registers `Some(..)` for dynamic costs, `None` for flat.
  The interp evaluates `cost_fn` against the live args inside one
  process-owned accounted dispatch operation used by every normal registry
  BIF path (`call_ext`, external funs, NIF-start, `bif*`, `gc_bif*`, and
  registry-backed intercepts). The JIT BIF shims use the equivalent frame-owned
  operation. The gc_bif paths previously charged
  *zero* BIF cost beyond the opcode baseline, so `length/1` (a
  `gc_bif1` guard BIF) was uncharged; this is itself a small fidelity
  fix that lands with Gap B).
- **BIFs converted (divisors verified against OTP 29.0.1 source):**
  - `erlang:length/1` -> `len(arg1) / 16` (`erl_bif_guard.c:311`).
  - `erlang:++/2`, `lists:append/2`, `lists:append/1` -> `len(arg1) /
    32` (`erl_bif_lists.c:62,75`, `ELEMENTS_PER_RED = 32`).
  - `erlang:list_to_binary/1` -> `len(arg1) / 8`
    (`erl_iolist.c:76,251`, `ERTS_IOLIST_SIZE_YIELDS_COUNT_PER_RED`;
    `len(arg1)` is the top-level cell count, a faithful proxy).
  - `erlang:binary_to_list/1` -> `len(arg1) / 256` (`binary.c:182,218`,
    `ERTS_B2L_BYTES_PER_REDUCTION = 256`; `len` counts binary bytes).
- **Declined as OTP-divergent (verified flat in OTP 29.0.1, no
  `BUMP_REDS`):** `erlang:setelement/3` (`bif.c:2966`),
  `erlang:make_tuple/2,3` (`bif.c:2996`), `crypto:hash` (the NIF does
  not call `enif_consume_timeslice`). The spec's 2.3 table listed
  these as `~size` / proportional, but the source charges the baseline
  1 -- converting them would be a *divergence* from C BEAM, so they
  stay flat (BEAM-compat is non-negotiable). `binary_to_list/3` takes
  a range and is left flat to avoid over-charging the whole binary;
  `/1` is the proportional one.
- **`process_info(self(), reductions)` now includes the in-flight slot
  spend** (`live_reductions = proc.reductions + (SLOT_BUDGET -
  fcalls)`), matching OTP's `rp->reds + erts_current_reductions`. The
  comment at `dreamvm-bif-erlang/src/process.rs:4037` already claimed
  this; the self-case intercept (`process_info_self_exec_state`) now
  actually serves the `reductions` key. Without it a self-read inside a
  tight loop returned the stale previous-boundary value, which made the
  Gap-B charge invisible to the differential probe.

Gates (all green):

- Differential `bif_reduction_cost.beam`
  (`crates/dreamvm/tests/bif_reduction_cost.rs`): asserts the
  `process_info(reductions)` delta GROWS with input size (10x input ->
  >= 1.5x reductions) for every converted BIF, and that a
  proportional-BIF loop YIELDS enough that a sibling interleaves
  (`tick` markers present). Tolerance band per 3.2 (monotone growth +
  yielding, never exact equality). OTP 29.0.1 reference slope captured
  in the fixture/test header; DREAM tracks the shape (length ~9x,
  append ~7x, b2l ~3x, l2b ~9x, all monotone). Failing-test-first
  verified: the flat-cost code produced ratio ~1.0 and zero growth.
- No existing reduction oracle touched with tight bounds: the gc
  accounting / fairness oracles use lower-bound + monotonicity and a
  proportional charge only raises the counts (still within band).
- HO + BIF behaviour oracles unchanged (results orthogonal to cost).

Gap C decision honoured: the charge is proportional but
*without slice+trap* -- a single call runs to completion in one slot,
then the negative `fcalls` carries into the next slot's tally.

### Chunk 2 Residual -- second tranche of trapping BIFs (Gap B) -- LANDED

Landed `feat(interp,bif): size-proportional cost for the trapping
lists/maps BIFs (K3 Gap B)`.

The yield/reduction sweep audited the rest of the classically-trapping
BIF surface (the ones OTP makes yield so they do not monopolise a
scheduler) and converted the flat-cost O(n) ones that DREAM diverged
on. Verified live against OTP 29.0 (`process_info(reductions)` delta
over a 10x input): each charged ~flat in DREAM but ratio ~5-13x in OTP.

- **Cost DSL `len(argN)` now counts map entries** (`ReprView::Map` +
  `ReprView::HamtMap` arms in `dreamvm-bif-macro/src/cost.rs`, alongside
  cons cells / binary bytes / tuple arity), so a `maps:keys/values`
  argument sizes proportionally.
- **BIFs converted (divisors verified against OTP 29.0 source):**
  - `lists:reverse/1,2` -> `len(arg1) / 40` (`erl_bif_lists.c:1147`,
    `CELLS_PER_RED = 40`; `lists_reverse_alloc` traps via `BIF_TRAP2`).
  - `lists:member/2` -> `len(arg2) / 16` (`erl_bif_lists.c:1115,1129`,
    `max_iter = 16 * reds_left`, traps; the scanned list is arg2).
  - `lists:subtract/2`, `erlang:--/2` -> `len(arg1) / 32`
    (`erl_bif_lists.c:574-595`, `ELEMENTS_PER_RED = 32`, LHS length-walk).
  - `maps:from_list/1` -> `len(arg1) / 40` (`erl_map.c:606`, ycf trap
    driver `iterations_per_red = 40`).
  - `maps:keys/1`, `maps:values/1` -> `len(arg1) / 15`
    (`erl_map.c:1242,2299`, ycf `iterations_per_red = 15`; `len` sizes
    the map argument via the new DSL arms).
- **Declined as OTP-faithful-flat (verified in OTP 29.0 source):**
  - `lists:keyfind/3`, `keysearch/3`, `keymember/3`
    (`erl_bif_lists.c:1304`): trap at `10 * CONTEXT_REDS` but DO NOT
    `BUMP_REDS` proportionally -- they return the baseline. For any list
    under ~40k cells the charge is flat; DREAM's flat `cost = 3` matches.
    The 40k trap point is Gap-C latitude (no slice+trap), accepted.
  - `erlang:split_binary/2` (`binary.c:476`): O(1), no `BUMP_REDS` / no
    trap -- sub-binaries share the bytes. DREAM's flat `cost = 1` is
    already correct.
- **Whole-term-walk BIFs (deep-term size) -- LANDED (Chunk 2 Residual 2):**
  see Chunk 2 Residual 2 below. `phash2/1,2` and `binary_to_term/1,2` now
  charge size-proportional reductions via a *post-hoc body-computed charge*
  (the work the BIF body already did), with NO double-walk. `term_to_binary`
  was investigated and DELIBERATELY left flat: OTP 29.0.1 charges it ~1
  reduction even at 1,000,000 nodes, so a proportional charge would diverge
  from C BEAM.
- **Note on the live charge path:** the `lists` crate also carries a v0.3
  static `BIF_REGISTRY` (`dispatch.rs`) with a flat `cost` field; that
  table feeds the compat-matrix / shim-caller xtask checks, NOT the
  runtime reduction charge. The live charge is the `#[bif]` `cost_fn`
  (the `inventory` path), the same one Chunk 2 used -- proven by the
  differential test (a flat build yields ratio ~1.0 and fails).

Gate: `crates/dreamvm/tests/bif_reduction_cost.rs::reductions_grow_with_input_size_for_trapping_bifs`
drives `slope_trapping/0` over the real `bif_reduction_cost.beam`
(OTP 29.0.1) and asserts monotone reduction growth (10x input -> >= 1.5x
reductions) for all six converted BIFs. Tolerance band per 3.2 (growth +
yield, never exact integers). Failing-test-first verified: reverting any
one BIF to flat cost produces ratio ~1.0 and fails.

### Chunk 2 Residual 2 -- whole-term-walk BIFs (deep-term size) -- LANDED

Landed `feat(interp,bif): post-hoc size-proportional cost for whole-term-walk
BIFs (K3 Gap B)`.

The residual Chunk 2 Residual left open: `phash2/1,2`, `binary_to_term/1,2`,
`term_to_binary/1,2` charge proportional to the *deep* term size (total node
count a single traversal visits), which the `len(argN)` cost DSL cannot size --
it measures only the top-level shape, charging flat (1) for a deeply-nested
term. The named blocker was the double-walk: computing the deep size *before*
dispatch (a `size(argN)` DSL primitive) would walk the whole term a second time,
doubling the work the BIF body already does.

**OTP 29.0.1 measurement (the BEAM-compat oracle, ADR 0008).** Measured
`process_info(reductions)` deltas before implementing anything:

| BIF | 10k-node deep | 1M-node deep | shape |
|-----|--------------:|-------------:|-------|
| `term_to_binary/1,2` | **1** | **1** | **FLAT** |
| `binary_to_term/1,2` | 470 | 46887 | proportional (~bytes/128) |
| `phash2/1,2` | 470 | 46877 | proportional (~nodes/N) |

The headline correction: **`term_to_binary` charges FLAT in OTP 29.0.1**, even
at 1,000,000 nodes. The spec table (2.3) and this doc's earlier deferred entry
asserted it charges proportional + traps; the source proves otherwise --
`external.c`'s size/encode passes only decrement the reduction budget when a
magic-bin trap *context* is created, which the common in-one-pass path does not
do (`erts_term_to_binary_simple` fast path `BUMP_REDS(p, 1)`; `enc_term_int`'s
`if (ctx && --r <= 0)` decrement is ctx-gated). Charging `term_to_binary`
proportionally would *diverge* from C BEAM, so it KEEPS `cost = 1`. (No
fabrication -- measured + cited.)

**Mechanism (no double-walk): post-hoc body-computed charge.** A thread-local
charge channel in `dreamvm-error` (`extra_reductions::charge_extra_reductions`
/ `take_extra_reductions`). The BIF body -- which already walks every node --
reports the work it did; the accounted interpreter and JIT dispatch operations
drain it *after* the body returns, scale it like every other charge, and add it
on top of the flat base cost.
The count is the BIF's own traversal count (one increment per node visited),
so there is no second walk. This is the DREAM analogue of OTP's
`BUMP_REDS(p, (initial_reds - reds) / PER_RED)`, where `initial_reds - reds`
is the work the single pass performed. Thread-local because a scheduler thread
runs one BIF body at a time and the value is set+drained within that one
synchronous dispatch (no yield interleaves), and the drain resets it so a body
that records nothing leaves the next BIF's drain at 0. The drain is part of the
shared accounted operation rather than repeated in individual dispatch arms,
so it cannot leak across BIFs regardless of which opcode erlc emits.
Spawn-target BIFs, which execute before a normal interpreter slot exists,
charge the child record and VM metrics through their scheduler bootstrap path.

Semantic intercepts do not inherit a cost from registry fallback entries. The
component that performs the live operation reports work it can observe without
a second traversal. `persistent_term:get/0` and `info/0`, for example, return
their visited entry count with the native outcome; the interpreter scales and
charges that count on direct and external-fun paths. OTP uses one reduction per
entry for both operations (`erl_bif_persistent.c` `persistent_term_get_0` and
`persistent_term_info_0`). Other persistent-term operations report no extra
work until their distinct update/trap ownership can be represented without
guessing from a registry stub.

What shipped:

- **`dreamvm-error`**: `extra_reductions` module (the thread-local channel).
- **`dreamvm-bif-erlang`**: `make_hash2_counted` returns `(hash, node_count)`
  (one count per `hash_one`); `phash2/1,2` charge `nodes /
  PHASH2_NODES_PER_REDUCTION` (32). `binary_to_term/1,2` charge
  `input_bytes / B2T_BYTES_PER_REDUCTION` (128, OTP's
  `B2T_BYTES_PER_REDUCTION`) -- the byte count is the payload the decode walk
  consumes, read O(1) from the input binary (not a re-walk). `term_to_binary`
  unchanged (flat).
- **`dreamvm-interp`**: `charge_post_hoc_bif_reductions` + drains at every BIF
  dispatch arm.

Divisors are calibrated to track OTP's *shape* (monotone in deep size,
comparable magnitude), not exact integers (3.2). The process-BIF dispatch path
(`binary_to_term`'s home) previously charged no BIF cost beyond the opcode
baseline; the post-hoc drain is its first reduction charge, a small additional
fidelity gain that lands with this residual.

Gate: `crates/dreamvm/tests/bif_reduction_cost.rs::reductions_grow_with_deep_term_size_for_walk_bifs`
drives `slope_deep/0` over the real `bif_reduction_cost.beam` (OTP 29.0.1). The
deep-term fixture is `{deep, [{K, K*K} || K <- 1..N]}` -- top-level length is a
constant 2 (a 2-tuple), so a `len(argN)` charge would stay flat; only a
deep-walk-derived charge grows with N. Asserts (1) `phash2`/`binary_to_term`
deltas GROW >= 1.5x over a 10x term, and (2) `term_to_binary` stays FLAT (the
guard against a future proportional-by-mistake regression that would diverge
from C BEAM). OTP reference captured in the test header. Failing-test-first
verified: neutralising the post-hoc drain makes the phash2 ratio collapse to
~0.3 and the test fails.

### Chunk 3 -- Differential fairness / starvation harness

- A reusable `.beam` fixture + harness that pins the *observable*
  must-fix: an expensive-BIF loop (or GC-heavy loop) in one process
  must yield like C BEAM so a sibling makes progress. Model on
  `crates/dreamvm/tests/ets_foldl_receive_park.rs` (park+resume pin)
  and the ho-bif `ho_bif_preempt.erl` interleave proof.
- **Gates:**
  - Single-scheduler: assert via the scheduler reschedule counter that
    the busy process yielded O(work / budget) times (0 pre-fix for the
    GC/BIF paths, O(n) post-fix).
  - Multi-scheduler (R1-R3 substrate): assert the sibling's markers are
    present when the busy work returns (concurrency proof).

### Chunk 4 -- JIT reduction accounting (Gap D) -- JIT scope

Tracked here as the same axis; mechanism deferred to the JIT crate plan
(`docs/crates/dreamvm-jit-cranelift.md`). The contract: a JIT-compiled
function must decrement `fcalls` at loop back-edges / call boundaries
and return `InterpError::Yielded` when the budget is exhausted, exactly
as the interpreter loop does (`dreamvm-interp/src/lib.rs:6383`). Gate:
a JIT tight-loop fixture that currently spins must yield and let a
sibling run.

---

## 5. Observable must-fix vs internal latitude (summary)

| Item | Class | Why |
|------|-------|-----|
| GC reductions == 0 (Gap A) | **observable must-fix** | fairness + `process_info(reductions)` undercount; GC-heavy proc monopolises scheduler |
| Flat cost on `length`/`++`/`append`/etc. (Gap B) | **observable must-fix -- LANDED** | O(n) BIF never yields; starvation under load + reductions undercount. Fixed: `len(argN)/D` DSL costs flow into the dispatch path via `cost_fn`; `length`->n/16, `++`/`append`->n/32, `list_to_binary`->n/8, `binary_to_list`->n/256 (OTP-verified). `setelement`/`make_tuple`/`crypto:hash` stay flat (OTP charges no proportional reds for them). |
| Flat cost on `reverse`/`member`/`subtract`/`--`/`maps:from_list`/`keys`/`values` (Gap B residual) | **observable must-fix -- LANDED** | same axis, second tranche. `reverse`->n/40, `member`->n/16, `subtract`/`--`->n/32, `maps:from_list`->n/40, `maps:keys`/`values`->n/15 (OTP-verified; DSL `len` extended to count map entries). `keyfind`/`keysearch`/`keymember` stay flat (OTP traps at 40k but does not `BUMP_REDS` proportionally); `split_binary` stays flat (O(1) in OTP). |
| Flat cost on `phash2`/`binary_to_term` (deep-term size, Gap B residual 2) | **observable must-fix -- LANDED** | deep-term-size, not expressible by top-level `len`. Charged post-hoc from the BIF body's own walk (no double-walk): `phash2`->nodes/32, `binary_to_term`->bytes/128. `term_to_binary` stays FLAT -- OTP 29.0.1 charges it ~1 reduction even at 1M nodes (measured), so proportional would diverge from C BEAM. |
| JIT charges 0 reductions (Gap D) | **observable must-fix** | unbounded monopolisation (worst case) |
| Proportional charge without slice+trap (Gap C) | **internal latitude** | scheduling effect preserved via fcalls carry; latency bounded by max_heap_size; not a documented contract |
| Exact per-BIF reduction integers | **internal latitude** | `process_info(reductions)` exactness is undocumented + version-unstable; tolerance band suffices |
| Exact GC `gc_cost` integer | match at unit level (formula cited + stable), tolerance at differential level | cheap to match exactly; no reason to deviate |
| Per-instruction baseline | already faithful | matches OTP modulo cited lowering differences |
| HO-BIF user-fun reduction counting | already faithful (just landed) | recursion-is-the-yield-point, more faithful than the old sync loop |
| Old-code live-frame scans | faithful | `check_process_code` and purge work is charged to the process that walks its frames, including OTP's stack-size term when the continuation stack is reached |

The discipline: a divergence that changes *which process runs next* or
*whether a process yields at all* is a BEAM-compat bug (must-fix). A
divergence in the exact integer a counter reports, within a tolerance
band that keeps tools and fairness correct, is latitude.
