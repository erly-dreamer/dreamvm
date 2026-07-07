# dreamvm-gc

Status: ready
Milestone: v0.6 (K3 reduction-accounting cluster)
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The per-process garbage collector for DREAM. Implements generational
copying collection in stop-the-world mode on a per-process heap,
matching BEAM's default GC algorithm. At v0.2, each process has its
own private heap and a single collector run; multi-pool GC variation
and concurrent / incremental strategies are deferred to v0.4+.

## Design background

BEAM uses a per-process generational copying collector: each process
heap is divided into a young generation (new-space) and an old
generation, with a minor collection copying live young objects to old
and a full sweep collecting both. Collection is stop-the-world for
the individual process (not the VM) -- other processes continue
running on other schedulers. This is the algorithm DREAM ships at
v0.2: minor + full collection, stop-the-world per-process, no
concurrent phases.

### BEAM defaults (OTP source citations)

- **Initial heap size: 233 words.** `erts/emulator/beam/erl_vm.h:66`,
  `H_DEFAULT_SIZE = 233`. DREAM maps "words" to "term slots" at v0.2
  (one `Term` value per slot).
- **Growth: OTP's precomputed `heap_sizes[]` table.** `erl_gc.c:265-291`
  builds a two-stage table: Fibonacci+1 for the first ~22 entries
  (seeded 12, 38), then 20% incremental growth past the 1.3MW
  inflection. A full generation grows to the next-larger table entry
  via `next_heap_size`, the binary search mirroring
  `erts_next_heap_size` (`erl_gc.c:310-337`). DREAM models the 64-bit
  BEAM (138 table entries). `heap_size`/`total_heap_size` are
  observable through `process_info/2`, so the size sequence must match
  C BEAM exactly -- the prior flat 1.5x approximation diverged after
  the first growth step.
- **Max minor GCs before full sweep: `u16::MAX`.** OTP initialises
  `erts_max_gen_gcs` to `(Uint16) -1` in `erl_init.c:839`. Full sweeps
  in practice are triggered by heap pressure (old-gen full), not by the
  counter alone. `set_max_minor_gcs` lets tests and spawn options
  override this (equivalent to `{fullsweep_after, N}` in OTP).
- **Escalation semantics (`fullsweep_after` wire).** Minor GC
  increments `minor_gc_count`; when the count at the START of a gc_minor
  call is `>= max_minor_gcs`, the call escalates to a full major GC
  instead, and the major resets the counter to 0. This matches OTP's
  `erl_gc.c` exactly: `major = (F_NEED_FULLSWEEP) || GEN_GCS(p) >=
  MAX_GEN_GCS(p)` (`:694`), minor only while `GEN_GCS(p) <
  MAX_GEN_GCS(p)` (`:800`), `GEN_GCS(p)++` after a minor (`:1480`),
  `GEN_GCS(p) = 0` in `major_collection` (`:1912`). `max_minor_gcs` is
  the live wire for the `{fullsweep_after, N}` process flag:
  `process_flag(fullsweep_after, N)` / spawn-default propagation calls
  `set_max_minor_gcs(N)`, so `N=0` makes every collection a fullsweep
  (`0 >= 0` on the first GC). Both the snapshot and the shipped
  `unsafe-arena` collectors honour the wire and reset on the major; the
  escalation + reset + `N=0` cases are proven by driven-GC tests for
  each path (`minor_gc_escalates_to_major_when_counter_saturates` /
  `arena_minor_gc_escalates_to_major_after_fullsweep_after_minors` and
  the `*_zero_makes_every_gc_a_fullsweep` pair). A full sweep is also
  triggered when the old generation is full *at the start of a minor-GC
  call*. `old_limit` starts at 0 -- OTP's unallocated old heap (`OLD_HEAP ==
  NULL`) -- and is sized ONCE, on the first tenure into an empty old gen, to
  `next_heap_size(size_before, 1)` (OTP's old-heap allocation, `erl_gc.c:1440`);
  after that it stays FIXED between fullsweeps, never chasing the cumulative
  old occupancy. A long-running garbage allocator that re-promotes a
  trickle of soon-dead garbage leaves the limit at that fixed size, so the
  accumulating cumulative old eventually crosses it and `old_full()` trips
  on the next minor-GC call, forcing the reclaiming fullsweep. Sizing
  `old_limit` to the cumulative occupancy instead was a latent runaway:
  `old_full()` never tripped, no fullsweep ever fired, and promoted dead
  terms accumulated in old forever (heap grew monotonically though the live
  set was bounded). The single-pass minor never escalates *mid-call*; the
  overflow it leaves is bounded by one collection's promotion and reclaimed
  on the next call. Guarded by
  `long_running_garbage_allocator_has_bounded_old_gen` (snapshot) /
  `arena_long_running_garbage_allocator_has_bounded_old_gen` (arena).
- **Post-fullsweep heap resize (grow + shrink).** After a major GC
  compacts survivors, `old_limit` (DREAM's analogue of OTP's post-sweep
  `HEAP_SIZE`) is recalibrated to occupancy, mirroring
  `adjust_after_fullsweep` (`erl_gc.c:2031-2066`): grow when survivors
  meet or exceed the limit, and **shrink** when survivors need under 25%
  of the limit (`4 * need_after < old_limit`), down to a table entry near
  `2 * need_after`, floored at `INITIAL_HEAP_SIZE`. Without the shrink,
  `process_info(total_heap_size)` (`young_limit + old_limit`) stays
  inflated vs C BEAM after a heap that grew then collapsed. `hibernate`
  shrinks more aggressively, to the minimal root footprint.
- **`next_heap_size` saturation vs `erts_exit`.** When a requested size
  exceeds the largest table entry, C BEAM calls `erts_exit(...)`
  (`erl_gc.c:335`). DREAM saturates at the top table entry instead --
  a deliberate resilience choice (resilience.md): DREAM degrades
  gracefully on user-supplied bytecode rather than aborting the VM, and
  a heap that large is already past the multi-tenant ceiling deferred to
  v0.6+. This is the one intentional deviation in the size policy.

### Algorithm at v0.2

BEAM's minor GC copies live terms from young to old by rewriting
in-heap pointers (the "copy + forward" idiom using `MOVE_CONS` /
`MOVE_BOXED` macros). DREAM's `Term` type stores its data in Rust-owned
allocations (`Vec`, `Box`) rather than in a flat word-addressed arena.
There is no pointer-forwarding phase: "copying" a live term means
moving it (semantically: checking liveness then either retaining or
dropping), since Clone would create a second copy which is not the
BEAM idiom. The post-GC invariant is identical to BEAM's: live terms
survive in their target generation, dead terms are freed. The mechanism
differs (Rust ownership + equality-based liveness vs pointer copying)
but the observable behaviour (term values, heap sizes) is the same.

The liveness check at v0.2 is a flat equality scan: a heap term is
"live" if it equals (`Term::eq`, i.e. `=:=`) any term in the root set.
This is correct when the heap holds top-level term values (which it does,
because `ProcessHeap::alloc` receives whole `Term` values). See the
open questions section for the `unsafe` question on sub-term sharing.

### v0.2 invariants for the liveness model

The flat-equality liveness check is sound under the following invariant,
which holds at v0.2:

> `Repr::Cons(Box<(Term, Term)>)` and `Repr::Tuple(Vec<Term>)` own their
> sub-Terms inline; sub-Terms are **not** separately heap-allocated via
> `ProcessHeap::alloc`. The only values pushed to `ProcessHeap::alloc`
> are whole top-level `Term` values from the interpreter's register file
> or stack.

If `dreamvm-process` (B1) later introduces a storage model where
sub-Terms are separately heap-allocated (e.g., storing the head of a
cons cell as an independent heap slot pointing into a larger structure),
the GC must switch to a full recursive reachability walk. That walk
likely requires `unsafe` or an arena redesign. This is tracked in Open
question #2.

### `ResourceDropHook` contract

Before a dead term is dropped, the heap invokes the registered
`ResourceDropHook` (if any). The hook is wired up by `dreamvm-process`
(B1), which holds both the heap and a resource registry.

Contract:
- Called exactly once per dead term, before the `Term`'s `Drop` runs.
- Called in an unspecified order relative to other dead terms in the same
  GC pass.
- The hook must not allocate into the `ProcessHeap` being collected.
- The hook must not panic.
- The production hook is `ForceCloseResourceDropHook`, installed at B2.
  See the `ForceCloseResourceDropHook` section below for details.

### Resource lifecycle

A Rust BIF returns a `Resource<FileHandle>` (from `dreamvm-resources`).
The resource is stored as a `Term`. When all term references are GC'd,
the resource's `Drop` hook runs. For scarce resources (file descriptors,
sockets), the `explicit-close BIF` pattern (`dreamvm-resources`) allows
deterministic release without waiting for GC.

### `ForceCloseResourceDropHook` -- last-reference gate (task #61)

`ForceCloseResourceDropHook` (in `crates/dreamvm-gc/src/hook.rs`) is the
production `ResourceDropHook` installed at B2. It runs a resource term's
destructor ONLY when the dropped term is the final `Arc` holder
(`resource_ref.strong_count() == 1`). If another holder is live -- a
message-passing copy in another process's heap, the inet/ssl
resource-table clone (`SOCKET_TABLE` / `LISTENER_TABLE`), or a
`controlling_process/2` handoff that transferred the socket before the
original term was collected -- `strong_count()` is `> 1` and the hook
is a no-op. The GC drops this term (decrementing the count) without
calling `force_close`; the destructor fires when the genuinely-last
holder is eventually collected.

This matches OTP's `enif_release_resource` / `nif_resource_dtor_prologue`
semantics (`erts/emulator/beam/erl_nif.c:2955-2972`): the NIF resource
destructor runs only when the last reference is released.

Practical consequence for sockets: the inet/ssl resource tables hold a
`Resource<T>` clone per registered socket, so a registered socket's
`strong_count` is always `>= 2` while the table entry is live. The GC
hook therefore never closes a still-registered socket, even if every
user-space `Term` copy has been collected. The fd is released by the
deterministic explicit-close path (`gen_tcp:close/1` / `ssl:close/1` /
the scheduler's `close_owned_sockets_for_owner` owner-EOL sweep), which
removes the table entry. Once the table entry is gone and the last user
term is collected, this hook's `strong_count() == 1` gate fires and runs
the `ResourceInner` destructor for the leftover allocation.

## Scope

- `ProcessHeap`: the per-process memory region with young and old
  generation areas.
- Minor collection (young-gen copy): promote live young terms to old;
  drop dead young terms (invoking the drop hook first).
- Full collection (major sweep): collect both generations; compact
  survivors into a fresh old generation.
- Root-set interface: the interpreter provides the root set (live
  stack slots, register file, message queue) to the collector.
- `ResourceDropHook` trait: defines the callback interface for
  `dreamvm-resources` to implement; invoked per dead term.
- Heap size policy: initial size (233 slots), OTP `heap_sizes[]`
  growth table + `next_heap_size` binary search, full-sweep trigger
  (old-gen full OR counter saturation).
- `hibernate`: collapses the heap to the minimal root footprint
  (matching `erlang:hibernate/3` semantics).
- `GcStats`: per-collection diagnostic counters + elapsed time;
  `reduction_cost()` returns OTP's `gc_cost(total_kept, 0)` charge for
  the scheduler to debit (K3 Gap A); `hibernate_reduction_cost()` returns
  `gc_cost(total_kept, total_kept)` for the hibernate full-sweep path,
  matching OTP `erts_garbage_collect_hibernate` (`erl_gc.c:1094-1101`).
  `gc_cost` is also exported free.
- `node_accounting`: node-wide GC aggregate (`record_gc` / `gc_totals`)
  feeding `erlang:statistics(garbage_collection) -> {NumGcs,
  WordsReclaimed, 0}`. `dreamvm-sched` calls `record_gc(&stats)` at the
  GC trigger site; `dreamvm-interp` reads `gc_totals()` in the
  `statistics/1` handler. "Words reclaimed" == reclaimed `Term` cells
  (`GcStats::total_dropped`), one machine word each under DREAM's
  NaN-boxed packing -- a faithful unit, not an approximation; boxed
  payloads (large binaries/maps) behind a `Term` are not separately
  word-walked (DREAM has no flat word-addressed heap), so the count is a
  lower bound on byte-level reclamation for those. See the module docs.
- `install_arena` / `exit_arena`: context-IN/OUT of the per-process young
  `Region` arena seam (the C4 copying-collector flip). `exit_arena` also
  clears the allocation-pressure cap.
- `arm_alloc_pressure_cap(young_limit)` / `young_alloc_pressure()`: the K3
  mid-slot allocation-pressure trigger surface. The scheduler arms the cap
  at context-IN (and re-arms after the boundary GC); `cons_alloc` trips the
  flag at the cap; the interpreter polls `young_alloc_pressure()` to force
  an early yield so the slot-boundary GC bounds the young gen. Feature-
  agnostic for callers (inert under the snapshot collector).

## Out of scope

### Out of domain

- **Atom interning.** Atoms are never GC'd; they live in
  `dreamvm-atom-table` which has its own lifetime.
- **Cross-process message copying.** When a message is sent, the
  term is deep-copied onto the recipient's heap. The copy operation
  is triggered by the messaging layer (`dreamvm-process`); GC owns
  the heap from which the copy is made, not the copy protocol.
- **Scheduler integration / preemption.** When to stop a process
  for GC is `dreamvm-sched`'s concern. GC exposes a "run
  collection" entry point; the scheduler decides when to call it.

### Deferred (with engineering reason)

- **Per-pool GC variation (throughput vs. latency).** v0.6-IN.
  Engineering reason: the multi-pool scheduler defines what pools exist
  and what their GC requirements are; building per-pool GC strategies
  before the pool taxonomy is stable produces dead variants.
- **Concurrent / incremental collection.** v0.6-IN. Engineering
  reason: concurrent GC requires write barriers woven into the
  interpreter fast path, which the Cranelift JIT must understand.
  Stop-the-world matches BEAM's per-process model and is correct today.
- **Atom GC.** v0.6-IN (large mark phase at atom table growth
  threshold). Engineering reason: atom GC requires a global mark
  phase across all process heaps and the full multi-pool scheduler.
- **JIT stack-map integration.** v0.6-IN with `dreamvm-jit-cranelift`.
  Engineering reason: JIT-aware GC requires stack maps that the JIT
  generates.
- **Differential oracle for GC pause distribution.** Criterion
  benchmarks. Engineering reason: GC pause is a performance observable,
  not a correctness observable; it belongs with the benchmark harness.
  Correctness is verified by the differential oracle on the GC-stress
  `.beam` workload.
- **Stress-level correctness validation.** Engineering reason: stress
  validation requires realistic root sets and a GC-intensive `.beam`
  fixture. The oracle generator and GC-stress fixture are wired via
  `crates/dreamvm-sched/tests/oracle_gc.rs`.
- **`unsafe` raw-pointer copying.** Open question #1 (see below). **C4
  cons-arena FIRST SLICE LANDED** -- but in `dreamvm-term`, not here. The
  investigation that opened C4 established that DREAM's cons cells are
  RAII-owned by `Term` values (freed via `Term::Drop` ->
  `tagged::cons_take`), not by `ProcessHeap` (a `Vec<Term>` structural-
  liveness bookkeeping structure that never touches an individual
  `ConsCell`). So the cons-allocation lever is a `dreamvm-term` slab pool
  (`crates/dreamvm-term/src/cons_pool.rs`, behind the ADR-0009
  `dreamvm-term/safe-cons-box` opt-out reverts to `Box`), NOT a
  `ProcessHeap` arena. Measured: **54.8% faster (2.21x) on sieve N=2000**,
  clearing the ADR-0009 gate; sound across cross-thread teardown via
  Arc-owned, live-cell-counted slabs (c4 section 9). The full OTP copying collector (the arena
  OWNS cons memory, `ProcessHeap` becomes the owner, RAII drops off, a
  reachability trace replaces structural liveness) is the deferred
  follow-on -- a whole-VM ownership flip, its own ADR amendment. See
  `docs/design/c4-cons-arena.md` and Open question #1.
- **C4 copying collector, S2 (the isolated Cheney kernel) LANDED in this
  crate.** `mod collector` (`crates/dreamvm-gc/src/collector.rs`, behind the
  `dreamvm-gc/unsafe-arena` feature, default OFF) is the first audited
  `#[allow(unsafe_code)]` module in `dreamvm-gc` -- the crate relaxes its
  inlined `[lints.rust] unsafe_code` from "forbid" to "deny" + the one
  allow-module under the feature. It builds the reachability-tracing copying
  kernel in ISOLATION: `Region` (a `Vec<Slab>` bump arena, from-space or
  to-space) + `bulk_reclaim` (drop the slabs wholesale), `evacuate(from:
  ConsPtr, &mut Region) -> ConsPtr` (forwarding-check, else bump-copy the
  16-byte cell + write the `TAG_MOVED` mark), and the two-cursor
  `cheney_collect(roots, &mut to_space)` scan (evacuate roots + rewrite slots
  in place via `Rootset`'s `&mut Term` seam, then scan to-space copying the
  transitive cons closure, re-reading the bump cursor each iteration so a deep
  spine is iterative -- no recursion, no stack overflow). The raw-cons
  primitives it builds on (`ConsPtr`, the forwarding mark, the region-private
  `Slab`, the word<->`Term` boundary) live in `dreamvm-term::arena_kernel`
  (co-located with the cons rep's provenance discipline); the collector is safe
  Rust over that typed facade. Boxed payloads are NOT moved (design section
  4.4). **NOT yet wired to the live GC** -- the ownership flip (cons `Drop` ->
  no-op, cons `Clone` -> word copy, `copy_into` -> `evacuate`, `gc_minor`/
  `gc_major` -> the Cheney scan) is S3; with the feature OFF the live VM is
  behaviour-identical. Gate: `cargo +nightly miri test -p dreamvm-gc --features
  unsafe-arena collector` GREEN (copy-once forwarding dedup on shared/cyclic
  graphs, improper lists, 50k-deep iterative spine, multi-slab roll-over,
  dead-cells-never-visited). See `docs/design/c4-copying-collector.md` (S2) and
  ADR 0009.

  **GAP-9 (2026-06-14): the `dialyzer --build_plt` UB abort is NOT a
  collector defect.** Investigation traced it to an upstream over-release
  of a boxed `Arc<Boxed::Fun>` in `dreamvm-interp`/`dreamvm-bif-erlang`:
  a freed `Arc` (read back as a `0x0` null-boxed `Term`) reaches
  `cheney_collect`'s `evacuate_word` -> `classify_word` ->
  `visit_boxed_interior_slots`, the most frequent *tripper* of the
  corruption, not its cause. Bisection: stubbing `reclaim_dead` to a no-op
  does NOT fix the crash, so the premature `Arc` free is the normal `Term`
  `Drop` path, not the GC's boxed-head reclamation. `reclaim_dead` drops a
  dead from-space cell's head/tail exactly once and the evac path MOVES a
  boxed reference into to-space via the forwarding mark (no inc/dec), so the
  collector's `Arc` accounting is balanced. Full evidence:
  `docs/process/backlog.md` GAP-9.
- **C4 copying collector, S3a (the scheduler arena seam) LANDED in this
  crate.** `ProcessHeap` (`heap.rs`) owns the per-process young and old
  cons `Region`s behind `unsafe-arena` (default OFF), alongside the existing
  `young`/`old` `Vec<Term>` snapshot-`=:=` liveness model used by the default
  build. The two regions now share one `Box<HeapRegions>` allocation: the boxed
  pointee keeps both region addresses stable across a by-value `Process` move,
  while spawn pays one region-pair allocation instead of two separate empty
  `Box<Region>` allocations. `ProcessHeap::young_region_ptr` still type-erases
  the young region's address to `*mut ()` (layer 4 `dreamvm-term` cannot name the
  layer-6 `Region`); `ProcessHeap::install_arena` + the crate-level
  `exit_arena` are the context-IN/OUT pair the scheduler calls, forwarding to
  `dreamvm_term::{set,clear}_current_arena`. With the feature OFF the field is
  absent and `install_arena`/`exit_arena` are no-ops, so the default build is
  byte-identical. Tests: `install_arena` installs THIS process's region,
  `exit_arena` clears it, the install is per-process (no cross-process
  contamination), and an installed arena bumps the process's young region under
  the flip. The default and custom initial `ProcessHeap::with_capacity` paths
  are pinned so the BEAM-visible young limit is preserved while the old heap
  starts unallocated. Miri-green under the feature. See
  `docs/design/c4-copying-collector.md` (S3a); the remaining deref side
  (boxed-trace reclamation and deeper copying-collector ownership work) stays in
  the C4 follow-on.
- **`unsafe` raw-pointer copying for the OLD-GEN promotion path.** Still
  open. Engineering reason: safe-Rust `Clone`-based promotion is correct
  today; the cons-arena win above is on the ALLOCATION path, not the
  promotion path. The promotion-path cost is quantified separately if the
  GC-stress criterion harness surfaces it.
- **GC reduction-cost charging into the scheduler (K3 Gap A) -- LANDED.**
  C BEAM charges GC work against the process reduction budget:
  `gc_cost(size_after, resize) = max(1, size_after/10 + resize/100)` per
  collection, applied via `BUMP_REDS(p, reds)` after `garbage_collect`
  (`erl_gc.c:219-230` the formula, `:962` the charge; minor return
  `:1539`, major return `:1928`). DREAM mirrors it: the free
  `gc_cost(live_words, resize_words)` helper (`stats.rs`) reproduces the
  formula exactly, and `GcStats::reduction_cost()` returns
  `gc_cost(total_kept, 0)` -- `total_kept` (`young_kept + old_kept`) is
  the DREAM analogue of OTP's post-GC `size_after`; `resize_words` is 0
  because DREAM reclaims into a fresh region rather than running OTP's
  separate resize-move, and that term never changes the dominant
  `size_after/10` component (`gc_cost(50, 50) == gc_cost(50, 0) == 5`).
  **Charge site:** the scheduler's slot-boundary GC
  (`dreamvm-sched/src/run_loop/mod.rs`, the `gc_minor_roots` call). The
  cost is carried out of the GC closure via a `Cell` and added to
  `proc.reductions` once the `proc.heap` borrow releases. It is added to
  the per-process reduction tally rather than debited from
  `Task.interp.fcalls` because DREAM runs the GC at the slot *boundary*,
  after the slot's `spent` (`SLOT_BUDGET - fcalls`) has already folded
  into `proc.reductions` and before the next slot resets `fcalls`; a
  `fcalls` debit there would be discarded by the reset. The observable
  effect matches OTP's `BUMP_REDS`: a GC-heavy process's reduction count
  reflects the collection work, so it is paced against allocation-light
  processes and `process_info(reductions)` shows the proportionality
  observers expect. The charge applies under both collectors (default
  snapshot and `unsafe-arena` Cheney) -- both report `young_kept`/
  `old_kept`. Pinned by `gc_reduction_count_oracle.rs` (exact per-size
  charge + proportional-to-live-heap monotonicity, both builds).
  *Residual closed (K3 Gap A):* `hibernate` and `hibernate_roots` now
  return `GcStats`; `GcStats::hibernate_reduction_cost()` uses
  `gc_cost(total_kept, total_kept)` (OTP `erl_gc.c:1094,1101`), charged
  at both hibernate call sites in `run_loop/mod.rs` and in
  `SignalDispatch::hibernate`. Full coverage: snapshot and arena paths,
  and the BIF-dispatch path.
- **Allocation-pressure GC trigger.** K3. **Slot-boundary trigger
  landed; mid-slot allocation-pressure trigger LANDED; `need` parameter
  RESOLVED.** The scheduler fires `gc_minor` when the young
  generation reaches its occupancy limit (`ProcessHeap::young_full()`),
  not at every slot boundary -- matching C BEAM's heap-full model
  (`beam_emu.c OpCase(test_heap)`, `erl_gc.c:728`). The previous per-slot
  trigger (`young_len() > 0`) churned the generational promotion path on
  every allocating slot; on `sieve:run(2000)` it fired ~123 `gc_minor`
  calls vs 8 under the heap-pressure gate (15x fewer). Heap-full safety
  holds because DREAM's young generation is grow-on-demand --
  `young_limit` is a GC *trigger* threshold, not a hard capacity -- so a
  deferred collection cannot overflow or corrupt the heap. Guarded by
  `sieve_via_scheduler_survives_heap_pressure_gc`
  (`dreamvm-sched/tests/gc_accounting_oracle.rs`).

  *Mid-slot allocation-pressure trigger (LANDED).* C BEAM ALSO collects
  mid-execution on allocation pressure: `test_heap`/`HAlloc` runs
  `erts_garbage_collect` immediately when an allocation would overflow the
  young generation against `HEAP_LIMIT(p)`
  (`erl_gc.c::erts_garbage_collect`, `beam_common.c` need-check), not only
  at the reduction-yield point. Under the copying collector (`unsafe-arena`)
  `cons_alloc` bumps the per-process young `Region` on every in-slot cons
  with no bound, so a process building a large list within one slot grew
  its young region unbounded until the reduction-budget yield
  (`CONTEXT_REDS = 4000` cells). The trigger arms a per-slot soft cap at
  `young_limit` (`dreamvm_gc::arm_alloc_pressure_cap`, set at context-IN
  and re-armed after the boundary GC); `cons_alloc`'s arena branch counts
  in-slot allocations (O(1)) and trips a thread-local pressure flag at the
  cap; the interpreter's reduction-boundary check polls
  `young_alloc_pressure()` and forces an early yield, so the existing
  slot-boundary GC fires immediately and bounds the young gen. It does NOT
  move where `gc_minor` runs (the slot-boundary path is unchanged), so the
  K3 Gap A `reduction_cost()` charge accounts a mid-slot pressure GC with
  no new wiring. Inert under the snapshot collector (cons does not bump the
  arena there; the young gen is already bounded by the per-boundary rootset
  snapshot). Guarded by `dreamvm-gc/tests/alloc_pressure_trigger.rs` (the
  load-bearing mechanism proof, both feature legs, failing-test-first
  verified) + `dreamvm-sched/tests/alloc_pressure_oracle.rs` (full-VM
  composition over a real `.beam`).

  *`need` parameter (RESOLVED, Open question #4).* OTP's `need` -- the
  extra contiguous heap words a caller requires, asserted to fit after the
  sweep (`ASSERT(need <= HEAP_LIMIT(p) - HEAP_TOP(p))`, `erl_gc.c:930`) --
  has no failure analogue in DREAM, because DREAM has no flat
  word-addressable young heap. Cons cells bump a slab-list arena
  (`Region::bump`) that rolls a fresh slab on demand (never fails); boxed
  terms (tuple/binary/bignum) each own a single `Box`/`Vec`; `op_test_heap`
  is a no-op (nothing to pre-reserve). So a large list/binary/tuple built
  atomically (`lists:seq(1, 100000)`) always allocates -- there is no
  contiguous free-word count an allocation can come up short against. The
  one genuine gap surfaced: the post-GC limit grew a single OTP table entry
  even when one slot's live set jumped several (a 1000-cell survivor set at
  a 233-word limit landed at 376, not 1598), lagging OTP's
  `process_info(heap_size)`. Fixed by `grow_to_fit(current, need)`: snap to
  the smallest table entry strictly greater than the post-sweep occupancy
  (OTP `next_heap_size(MAX(size_before, need), 0)`, minor `erl_gc.c:1462` /
  fullsweep `:2042`), applied at every minor + major grow site, both
  builds. Guarded by `gc_minor_grows_to_fit_oversized_live_set` (snapshot)
  + `gc_minor_arena_grows_to_fit_oversized_live_set` (arena), both proving
  a 1000-cell single-slot alloc succeeds, survives GC intact, and the heap
  snaps to fit; + `grow_to_fit_snaps_to_the_need_in_one_step` (helper
  boundaries). Failing-test-first verified. *Still deferred:* a per-BIF
  allocation budget (a single mega-allocating BIF like `lists:seq/2` builds
  atomically, mirroring OTP's in-BIF `HAlloc`; the dispatch-loop trigger
  cannot interrupt mid-BIF).
- **Live-tagged root subset vs full x_regs.** K3-adjacent. v0.6-IN.
  C BEAM scans only the `live`-tagged prefix of the register file as GC
  roots (`beam_common.c:1325,1386,1654`). DREAM's flip-OFF default still
  passes the full 1024-slot `x_regs` plus the full `y_stack`
  (conservative-correct under the structural-`=:=` snapshot model).
  **Under the copying-collector flip (`unsafe-arena`) this is narrowed by
  C12 (`dreamvm_interp::resume_live_x_extent`, c4-copying-collector.md
  9.11.15):** the slot-boundary GC reads the live-X bound from the resume
  op (OTP's `p->arity`-at-context-switch -- the args of a `call`, or the
  `live` operand of `allocate`/`test_heap`/`gc_bif`), never the stale
  recorded hint. Sound (54/54 + poison-clean) and ~19% faster on the
  GC-heavy scheduler path (sieve N=5000). The y-stack stays conservatively
  rooted (the C6 invariant); a precise y-extent is a separate follow-on.
- **GC reduction-count oracle.** K3. v0.6-IN. Per ADR 0008 the
  GC-stress oracle should pin the reduction count, not just the final
  return value. Engineering reason: no reduction cost to assert against
  until GC charging lands; the oracle field is added with the charging
  work.

## Definition of done

- `ProcessHeap` type defined with young and old generation areas. ✓
- Minor collection and full collection implemented; live objects
  promoted / retained correctly; dead objects freed post-collection. ✓
- Root-set interface defined; interpreter can hand off its live
  `Term` set. ✓
- `ResourceDropHook` trait defined; invoked for dead terms. ✓
- Heap size policy (initial size, growth, shrink) implemented. ✓
- Constructed-input tests: allocation, minor GC survivor promotion,
  full GC of old + young, drop hook fires for dead terms, escalation
  to major on counter saturation, hibernate collapses heap, hibernate
  fires drop hook for dead terms. ✓
- Gates: fmt, build, clippy -D warnings, test, check-layers. ✓
- [x] ADR 0005 7-item release-readiness checklist (Z3 walk: clean).

## Performance budget

- Minor collection pause: under 1ms for heaps up to 512 KB of live
  data. Target derived from BEAM's typical minor-GC latency budget.
- Full collection pause: under 10ms for heaps up to 4 MB live.
- Benchmarks: criterion harness (C4 chunk); GC pause distribution
  histograms included.

### Wire-up status

The GC implementation is correct in isolation against its 28 unit
tests + 1 doctest. **v0.3 D2 wired the runtime trigger**:
`Scheduler::run_one` calls `proc.heap.gc_minor(&roots, ...)` at
every slot boundary; `gc_minor` auto-escalates to `gc_major` on
counter saturation or old-gen-full. The GC-stress oracle at
`crates/dreamvm-sched/tests/oracle_gc.rs` plus the `gc_stress.beam`
fixture validate the minor path against OTP 29.0.1 (4 entries:
N=0,1,10,500). Major-GC escalation continues to be validated at
unit level in `dreamvm-gc::heap::tests::minor_gc_escalates_to_major_when_counter_saturates`
since the slot-boundary trigger with the default `MAX_MINOR_GCS =
u16::MAX` does not naturally saturate on integer-accumulator
workloads. A force-escalation oracle entry lands when `SpawnOpts`
gains a `max_minor_gcs` knob (deferred to v0.3+ interp grow).

The `ResourceDropHook` slot is wired: B2 (`dreamvm-rust-process`)
ships `ForceCloseResourceDropHook` (in this crate), and the runtime
installs it at the GC call sites -- `dreamvm-sched`'s per-slot
trigger and `dreamvm-process`'s hibernate path. Paths that cannot
hold `Repr::Resource` terms, and this crate's own unit tests, pass
`None`. The hook runs a resource term's destructor when the GC
collects its last reference (`strong_count() == 1`), matching OTP's
`enif_release_resource` refcount semantics.

See `crates/dreamvm-sched.md` "BEAM-compat deviations" for the
two interim shapes this wire-up ships: trigger-on-every-slot
(vs C BEAM's need-driven allocation-pressure trigger) and
full-x_regs root set (vs C BEAM's `live`-tagged subset). Both
narrow at v0.3+ when the relevant interp grow items land.

## Test strategy

- **Constructed-input tests**: allocation fills young gen; minor
  GC promotes survivors; major GC reclaims dead old-gen; pointer fixup
  is correct (no dangling references); `ResourceDropHook` fires exactly
  once per dead term; escalation to major on counter saturation; major
  GC shrinks `old_limit` when survivors collapse below the 25% threshold
  (matching `adjust_after_fullsweep`); hibernate collapses heap; hibernate
  fires drop hook for dead terms; hibernate returns `GcStats` with
  `hibernate_reduction_cost() == gc_cost(live, live)` (K3 residual).
  31 unit tests + 1 doctest. All pass.
- **Real fixtures**: a GC-stress `.beam` fixture (compiled from `.erl`
  against pinned OTP) that allocates heavily and exercises promotion.
  Committed under `dreamvm-test-fixtures` at C3.
- **Differential tests against C BEAM**: C3 chunk. The GC-stress
  workload's observable output (final term value, no crashes) is
  compared against C BEAM on the same fixture.

## Runtime stance

Sans-io. No async, no I/O, no `tokio`. GC runs synchronously in
the process's scheduler slot. Per ADR 0002, layer-6 crates that
are not the scheduler may be sans-io.

### Off-heap retention-store rule (standing discipline, arc-A)

Any new LONG-LIVED `Term` store that outlives the owning process's heap --
a Rust `static`, a global registry, a shared `Arc`, a cross-process
retention -- MUST detach at the boundary via `OffHeapTerm` /
`copy_into(off_heap)` so the stored term is heap-independent and atomic under
the moving collector. A LIVE-arena destination (mailbox send, trap-resume,
ETS read copy-out) stays raw and is covered by the debug-build
`Term::debug_assert_off_heap` checker. Storing a raw process-heap `Term` in
process-independent state is a use-after-free once that process GCs/exits --
the "arc-A" class (tid_term, system_monitor/profile, the `system_flag`
trace-config statics; enumerations of "all such sites" have been wrong three
times, so ground truth is ASan under a workload that exercises the source,
never a grep). See `docs/perf/experiments/serving-multisched-stall.md`
(THIRD STRIKE) + the permanent ASan slice `docs/perf/rigs/trace_config_uaf.escript`.

## Dependencies

- `dreamvm-term` (path dep, layer 4). The `Term` type that GC traces
  and promotes.
- No dependency on `dreamvm-resources` at v0.2. The `ResourceDropHook`
  trait is defined here; `dreamvm-resources` (A5) implements it;
  `dreamvm-process` (B1) wires the concrete impl into `ProcessHeap`.
  This avoids a circular dependency (resources at layer 5, GC at
  layer 6 -- GC depending on resources is fine layering, but the
  resources stub has no API yet at A6 shipping time).

## Open questions

0. **GAP-9 -- cross-generational dangling young pointer (flip-ON minor GC)
   -- RESOLVED (slot-1, 2026-06-14).** ASan pinned a heap-use-after-free in
   the generational minor-GC scan during the `dialyzer --build_plt --apps
   erts` boot fan-out (a READ at `ConsPtr::head_word` of a young `Region`
   Slab freed by a PRIOR minor GC's `bulk_reclaim`). The earlier write-up
   here hypothesised a **missed interior-pointer rewrite inside the
   collector** (a missed forwarding in `drain_pending` / `pending_old_cons`).
   A precise, cheap repro **refuted that**: the actual root cause is a
   **rootset-completeness bug in `dreamvm-sched`, not a collector forwarding
   miss.** The collector rewrites every root it is handed correctly.

   **The smoking gun.** A new `DREAMVM_GC_LEAK_POISON`-gated, O(freed-ranges)
   tripwire in `evacuate_word` (`debug_dangle_tripwire`) fires the moment a
   cons classified "not from-space" addresses a slab a prior minor GC freed
   -- at the GC that re-encounters the dangle, before the UAF deref. On the
   dialyzer repro it fired during **`root-evacuation`** (not the in-place
   old-cons or boxed-interior scan), and the already-wired C9 missed-root
   finder named the holder: **`x_regs[12..16]`** held live cons values whose
   `owner == the collecting process itself`, "omitted from the GC rootset."
   So a prior minor GC of *this* process dropped those X registers from its
   rootset; their young cells were never promoted, were bulk-reclaimed, and
   the next slot's GC re-encountered the dangling X register -> the SIGSEGV.

   **The cause = the C12 X-register rootset narrowing.** Under the flip the
   slot-boundary GC narrowed the X rootset to `resume_live_x_extent(resume_op)`
   on a reduction-exhaustion yield (design 9.10.1 / 9.11.15), on the premise
   that the resume op's arity/`live` operand bounds every live X register
   (OTP's `p->arity`-at-context-switch). The dialyzer boot disproved that for
   DREAM: live cons values sat in `x_regs[12..16]` above a resume-op bound
   below 12.

   **The fix = revert C12; root the FULL allocated X register file under the
   flip**, mirroring the C6 Y-stack decision exactly (the exact live X extent
   at an arbitrary slot-boundary GC point is not reliably recoverable from
   the resume op in DREAM, the same conclusion C6 reached for the Y stack).
   `crates/dreamvm-sched/src/run_loop/mod.rs` -- `effective_hint` is now
   `None` under `unsafe-arena` (full-bank fallback). Conservative-correct
   against a silent UAF; the narrowed model was a perf lever (~19% sieve
   N=5000), reinstated only behind a sound, independently-verified live-X
   source. The flip-OFF (`--no-default-features`, ADR-0008 oracle) path keeps
   the recorded-hint model, unchanged.

   **Forwarding invariant (restated, and PROVEN sound, not the bug).** After
   a minor collection, no live reachable word points into the freed young
   from-space -- *provided the rootset is complete*. The collector upholds
   this for every root + interior it traces: `cheney_collect_with_start`
   evacuates + rewrites every root slot, the to-space cursor rewrites every
   promoted cell's head/tail, `drain_pending` scans every reached old cell
   in place (`pending_old_cons`) and every reached boxed interior
   (`pending_boxes`), each deduped by the `visited` set. The new
   `old_boxed_interior_young_edge_is_rewritten_across_consecutive_minor_gcs`
   regression test proves the boxed-interior old->young edge is rewritten
   across consecutive minor GCs (the inets/dialyzer shape) and is Miri-clean.
   The invariant's missing precondition was rootset completeness, owned by
   the scheduler -- now restored. See `docs/process/backlog.md` GAP-9 and
   `docs/design/dialyzer-typer-compat.md`.

1. **`unsafe` raw-pointer copying for the promotion path.** At v0.2,
   "copying" a live term is moving the Rust-owned `Term` value from the
   young `Vec` to the old `Vec`. This is correct and safe. A BEAM-faithful
   flat-arena GC would use raw pointers and `ptr::copy` for sub-word-level
   copying, which requires `unsafe`. The engineering case for lifting
   `#![forbid(unsafe_code)]`: if the criterion benchmarks (C4) show the
   move/drop promotion cost is measurable under the GC stress fixture, a
   flat-arena redesign with `unsafe` copying would recover it.

   Candidate approach: a Cargo feature flag (`unsafe-gc`) that selects
   between the current safe `Vec<Term>` arena and a future raw-pointer
   arena. The safe path stays the default; the `unsafe-gc` feature is
   opt-in and gated on C4 benchmark evidence. No `forbid` lifting needed
   until then -- `unsafe` blocks land only inside the feature-gated path,
   each with a safety comment citing the invariant (aligned, non-aliased
   heap words, no concurrent access). Defer until C4 data is available.

2. **Sub-term sharing and the flat equality liveness check.** The v0.2
   liveness check is `roots.iter().any(|r| r == term)` -- a flat `=:=`
   equality scan. This is correct when the heap holds top-level `Term`
   values (the only caller is `ProcessHeap::alloc`, which receives whole
   terms). If a future consumer stores sub-terms (e.g., the head of a
   cons cell) as separate heap allocations pointing into a larger
   structure, the flat equality check would fail to find them live and
   they would be incorrectly freed. The proper fix is a full recursive
   reachability walk with pointer-based forwarding (which requires `unsafe`
   or a redesigned arena). This is deferred until `dreamvm-process` (B1)
   establishes the actual root-set construction pattern.

3. **Old-gen initial capacity -- RESOLVED (2026-07-03).** DREAM used to
   pre-allocate `old_limit = 2 * INITIAL_HEAP_SIZE` (466 slots) at spawn, but
   OTP's old heap starts at zero (`OLD_HEAP(p) == NULL`, `erl_process.c:12594`)
   and is allocated only when the first minor GC finds mature data to promote,
   sized to `erts_next_heap_size(size_before, 1)` (`erl_gc.c:1429`/`1440`). The
   pre-allocation was observable: a freshly spawned process reported
   `process_info(total_heap_size)` = 699 and `garbage_collection_info`
   `old_heap_block_size` = 466, where OTP 29.0.1 reports 233 and 0 for the same
   probe. **Fix:** `old_limit` starts at 0 (`with_capacity`); `old_full()`
   treats `old_limit == 0` as "old heap unallocated, not full" (so the first GC
   stays a minor, never a spurious major); `size_limits_after_minor` sizes old
   to `next_heap_size(size_before, 1)` on the first tenure (`old_before == 0 &&
   old_after > 0`), aligning the code with the OTP-faithful policy already
   documented on that function. Verified end to end: `hp:t/0`
   (`process_info(total_heap_size)` of a fresh spawn) returns 233 through the
   real VM, matching OTP. Guarded by
   `fresh_heap_old_gen_starts_unallocated_matching_otp` (both feature legs).

4. **`need`-driven escalation parity with BEAM.** RESOLVED (K3). OTP's
   `need` (the contiguous heap words a caller requires, asserted to fit
   after the sweep -- `erl_gc.c:930`) has no failure analogue in DREAM:
   there is no flat word-addressable young heap an allocation can come up
   short against. Cons cells bump a slab-list arena that rolls a fresh slab
   on demand (`Region::bump`, never fails); boxed terms each own a single
   `Box`/`Vec`; `op_test_heap` is a no-op. A large list/binary/tuple built
   atomically (`lists:seq(1, 100000)`) always allocates. A `gc_with_need`
   API would have nothing to enforce. The one real divergence the
   investigation found -- the post-GC limit stepping a single OTP table
   entry when a slot's live set jumped several -- is fixed by `grow_to_fit`
   (snap to OTP's `next_heap_size(MAX(size_before, need), 0)` sizing) at
   every minor + major grow site, both builds. See the "Allocation-pressure
   GC trigger" entry's `need` paragraph above and
   reduction-cost-model.md "Chunk 1 Residual 2b".
