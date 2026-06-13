# Reduction cost model -- C BEAM parity for scheduling fidelity (K3)

## Status

Design + decision. Spec source: `docs/process/backlog.md`
"## GC + reduction model (K3 cluster)" + the K3 residuals in
`docs/process/v0.6-readiness-audit.md`. This doc decides the fidelity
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
- **HO-BIF user-fun calls** -- the just-landed trap+resume work
  (`docs/design/ho-bif-yieldable.md`,
  `feat(bif): yieldable native HO lists/maps BIFs`) makes each
  user-fun call in `lists:sort/2`, `maps:merge_with/3`, etc. a normal
  reduction-counted dispatch step. Each `setup_closure_entry` charges 1
  (`dreamvm-ets/src/registry.rs:2072` for the EtsFold template) *and*
  the fun body dispatches under the normal per-instruction charge. This
  is strictly *more* OTP-faithful than the old synchronous loop and is
  the correct model -- the recursion is the yield point, exactly as OTP
  (the ho-bif doc section "Reduction accounting parity", 6.7). **No gap
  here; flagged so a perf comparison does not misread the higher counts
  as a regression.**

### 2.2 Gap A (must-fix): GC charges zero reductions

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

### 2.3 Gap B (must-fix for the worst offenders): flat cost on
size-proportional BIFs

The cost DSL supports `len(argN)` (`dreamvm-bif-macro/src/cost.rs:115`:
walks cons cells / counts binary bytes / falls back to 1) and the
arithmetic combinators (`Add`/`Sub`/`Mul`/`Div`, `:165-189`). **No
production BIF uses it.** A scan of every `#[bif(...)]` attribute shows
only fixed integer costs (338x `cost = 1`, 62x `cost = 5`, ...; zero
`len(argN)` uses). The size-proportional BIFs charge flat:

| BIF | DREAM cost | OTP cost | DREAM site |
|-----|-----------|----------|------------|
| `erlang:length/1` | flat 1 | `n/16` + trap | `dreamvm-bif-erlang/src/stdlib.rs:125` |
| `erlang:++/2` | flat 3 | `n/32` + trap | `dreamvm-bif-erlang/src/stdlib.rs:2475` |
| `lists:append/2,1` | flat 3 | `n/32` + trap | `dreamvm-bif-lists/src/construction.rs:246,280` |
| `erlang:setelement/3` | flat 1 | `~tuple_size` | `dreamvm-bif-erlang/src/stdlib.rs:270` |
| `erlang:make_tuple/2,3` | flat 1 | `~size` | `dreamvm-bif-erlang/src/stdlib.rs:301,322` |
| `erlang:list_to_binary/1` | flat 1 | `~size` | `dreamvm-bif-erlang/src/stdlib.rs:3675` |
| `erlang:binary_to_list/1,3` | flat 1 | `~size` | `dreamvm-bif-erlang/src/stdlib.rs:3718,3767` |
| `crypto:hash` (large) | flat | proportional | backlog "Proportional reduction costs" |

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

### Chunk 1 -- GC reduction charging (Gap A, the headline)

- `dreamvm-gc`: add `reduction_cost: usize` to `GcStats`
  (`stats.rs:29`); compute it in `gc_minor_refs` / `gc_major_refs`
  (`heap.rs:476`, `:581`) via a `gc_cost(live_words, resize_words)`
  helper that reproduces `erl_gc.c:219-230` exactly (the
  `gc_reduction_count_oracle.rs::otp_gc_cost` helper is the reference).
  `live_words = young_kept + old_kept`.
- `dreamvm-sched`: at the GC site (`run_loop/mod.rs:1314`), after
  `gc_minor_roots`, `charge_reductions(stats.reduction_cost)` scaled by
  the policy multiplier. (The charge debits the *current* slot's
  `fcalls`; since GC runs at the slot boundary, this carries into the
  next slot's `reds_used` tally -- the same carry mechanism as a
  boundary BIF overshoot.)
- **Gates:**
  - Un-ignore `crates/dreamvm-gc/tests/gc_reduction_count_oracle.rs`
    (all `#[ignore]` removed; the `TODO(K3)` asserts activated):
    `minor_gc_empty_heap_charges_one_reduction` (cost == 1),
    `minor_gc_ten_live_terms_charges_one_reduction`, and the larger-heap
    cases assert `stats.reduction_cost == otp_gc_cost(live, resize)`.
    This is exact-formula matching at the *unit* level (cheap, the
    formula is cited and stable) -- distinct from the tolerance band at
    the differential level.
  - Tighten `crates/dreamvm-sched/tests/gc_accounting_oracle.rs`: the
    `reductions_delta_minimum = 500` lower bound rises toward the OTP
    ~176000 reference for `gc_stress(500)`, asserted within a tolerance
    band (e.g. +/- 30%), not exact. Failing-test-first: write the band
    against current code, watch it report the undercount, then land
    Chunk 1.
  - New differential fixture `gc_fairness.beam`: two processes, one
    allocation-heavy (forces GCs), one allocation-light, both running a
    fixed instruction count. Assert the heavy process accumulates more
    reductions than the light one by a margin matching OTP's ordering
    (the light process must get scheduler time the heavy one no longer
    monopolises). This is the observable must-fix pin.

### Chunk 2 -- Size-proportional BIF costs (Gap B)

- Extend the cost DSL's `len(argN)` to count tuple arity (it covers
  cons cells + binary bytes today; `dreamvm-bif-macro/src/cost.rs:145`).
  Add a `tuple_size` shape or fold tuple arity into `len`.
- Convert the flat-cost BIFs in the 2.3 table to DSL costs:
  `length/1` -> `len(arg1) / 16`; `++/2`, `append/2,1` -> `len(arg1) /
  32`; `setelement/3`, `make_tuple/2,3`, `list_to_binary/1`,
  `binary_to_list/1,3` -> size-proportional with a documented divisor.
- **Gates:**
  - Differential `bif_reduction_cost.beam`: for each converted BIF,
    run it over a large input and assert `process_info(reductions)`
    grows proportionally with input size (slope within tolerance of
    OTP's), and that the process yields >= `ceil(n / (divisor *
    budget)) - 1` times. Failing-test-first against the flat-cost code
    (slope ~0, yields 0).
  - The existing HO oracle + BIF behaviour oracles must stay green
    (RESULTS unchanged -- cost is orthogonal to the returned value).
  - `crypto:hash` proportional cost (backlog
    `docs/process/backlog.md:1392`) folds in here as one more table row.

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
| Flat cost on `length`/`++`/`append`/etc. (Gap B) | **observable must-fix** | O(n) BIF never yields; starvation under load + reductions undercount |
| JIT charges 0 reductions (Gap D) | **observable must-fix** | unbounded monopolisation (worst case) |
| Proportional charge without slice+trap (Gap C) | **internal latitude** | scheduling effect preserved via fcalls carry; latency bounded by max_heap_size; not a documented contract |
| Exact per-BIF reduction integers | **internal latitude** | `process_info(reductions)` exactness is undocumented + version-unstable; tolerance band suffices |
| Exact GC `gc_cost` integer | match at unit level (formula cited + stable), tolerance at differential level | cheap to match exactly; no reason to deviate |
| Per-instruction baseline | already faithful | matches OTP modulo cited lowering differences |
| HO-BIF user-fun reduction counting | already faithful (just landed) | recursion-is-the-yield-point, more faithful than the old sync loop |

The discipline: a divergence that changes *which process runs next* or
*whether a process yields at all* is a BEAM-compat bug (must-fix). A
divergence in the exact integer a counter reports, within a tolerance
band that keeps tools and fairness correct, is latitude.
