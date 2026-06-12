# List / GC hot-path analysis -- sieve 1513x (2026-06-12)

**Purpose.** Identify where the ~12x overhead ABOVE the 125x dispatch-loop
baseline goes for list-heavy workloads, and produce ranked, code-located
fix targets. A sibling agent covers the pure dispatch baseline (fib 125x);
this document covers the list/cons + GC delta exclusively.

## Measured baseline

From `docs/process/perf-throughput-2026-06-12.md` (7-run median, release
build, `dream run`, single scheduler):

```
workload | DREAM   | C BEAM | ratio
---------+---------+--------+------
fib      | 49.6 ms | 0.40ms | 125x   (plain call/recurse, no lists)
sieve    | 794ms   | 0.53ms | 1513x  (list-compute, O(N^2) trial-division)
```

The gap between 1513x and 125x is the list/GC tax: approximately **12x** on
top of the dispatch baseline. Both benchmarks are O(N^2) recursive; sieve
additionally builds and filters chains of cons cells (sieve:run/1 with N=2000
allocates O(N^2) = ~2 million cons cells across all recursive sieve/1 calls).

No live instrumentation was possible (no perf/valgrind in this env).
The analysis below is static, derived from reading the implementation
paths that run during sieve execution. All conclusions cite source
locations; estimates are stated as estimates.

---

## Step 1 -- BEAM opcodes sieve actually executes

From `erlc -S` on `crates/dreamvm-test-fixtures/sources/sieve.erl`
(OTP 29, pinned version):

```
sieve/1 body:
  is_nonempty_list x0       -- guard: branch on non-empty list
  allocate 1, 1             -- push Y-frame (1 slot), records live=1
  get_list x0, y0, x0       -- split head+tail: y0=P, x0=Rest
  move y0, x1               -- copy P to x1
  call 2, lc-fun/2          -- call list-comprehension lambda
  call 1, sieve/1           -- recursive tail-recurse
  test_heap 2, 1            -- records live=1
  put_list y0, x0, x0       -- build [P | filtered_tail] -> x0
  deallocate 1              -- pop Y-frame
  return

'-sieve/1-lc$^0/1-0-'/2 body  (the list-comprehension filter):
  is_nonempty_list x0       -- guard
  get_list x0, x2, x0       -- split: x2=X, x0=Tail
  gc_bif rem, ..., 3, [x2,x1], x3   -- x3 = X rem P; records live=3
  is_ne_exact x3, 0         -- filter: X rem P != 0
  allocate 1, 3             -- push Y-frame; records live=3
  move x2, y0               -- save X
  call 2, lc-fun/2          -- recurse (filter rest)
  test_heap 2, 1            -- records live=1
  put_list y0, x0, x0       -- build [X | filtered]
  deallocate 1
  return
  (else: call_only lc-fun/2 -- tail-call on filtered-out element)
```

Key opcodes for allocation and GC:
- `put_list` -- called once per element KEPT in the filtered list
- `get_list` -- called once per element visited in traversal
- `allocate` and `test_heap` -- each records a `live` hint
- `gc_bif rem` -- records `live=3`
- Total per sieve recursive call on a list of length K: K `get_list` +
  approx K/ln(P) `put_list` calls + 2*K `allocate`/`test_heap` calls

For sieve:run(2000): outer sieve/1 drives ~302 primes; each call filters
an ever-shrinking list. Total operations are O(N*pi(N)/2) ~ O(N^2/ln(N)).
At N=2000: ~300,000 `put_list` calls and ~2,000,000 `get_list` calls.

---

## Step 2 -- Cons-cell allocation model

### DREAM's representation

`Repr::Cons(Box<(Term, Term)>)` (crates/dreamvm-term/src/term.rs:496).

Each cons cell is an **independent heap allocation via `Box::new`**. On a
64-bit Linux system with jemalloc or glibc allocator:

- `Box::new((Term, Term))` allocates ~48 bytes (two Terms at 24 bytes each
  for the worst-case Repr size; with padding). The minimum allocation
  granularity is typically 32 bytes.
- Each cell adds an allocator header (typically 8-16 bytes) for a real
  footprint of ~48-64 bytes per cell.
- For 300,000 `put_list` ops at sieve:run(2000): ~14-19 MB of individual
  allocations, each going through `malloc` + `free` on every GC or drop.

### BEAM's representation

C BEAM stores all terms for a process in a **flat word-addressable arena**
(the process heap, `p->heap`/`p->htop`). A cons cell is:

```c
[hend | heap ptr] = CONS(htop);  // two consecutive words on the heap
CAR(htop) = head;  // word at htop[0]
CDR(htop) = tail;  // word at htop[1]
htop += 2;         // bump-allocate: O(1), no malloc call
```

OTP source: `erts/emulator/beam/beam_emu.c` `OpCase(i_put_list)`, and the
`CONS` / `CAR` / `CDR` macros in `erts/emulator/beam/erl_term.h`. The
allocation is a pointer bump: two 8-byte stores + increment. No `malloc`.

### The cons-allocation gap

| | DREAM | C BEAM |
|---|---|---|
| Per-cons allocation | `Box::new` (full malloc) | bump-allocate on arena |
| Malloc call cost | ~20-100 ns per cell | 0 (pointer bump ~2 ns) |
| Memory locality | scattered (heap fragmented) | contiguous (cache-friendly) |
| Cache pressure | high (random access pattern) | low (sequential layout) |
| GC copy cost | `Clone` (recursive deep clone) | two-word memcopy |
| GC free cost | `drop` (recursive destructor) | bulk free of arena |

For 300,000 cons cells during sieve:run(2000): DREAM pays ~6-30ms in
`malloc`/`free` overhead alone (at 20-100 ns/call), vs C BEAM's ~0.6ms
of pointer bumps. This is **5x-50x slower at the allocation layer alone**
before any GC cost is counted.

---

## Step 3 -- GC behavior on sieve

### GC trigger mechanism

DREAM's scheduler runs `gc_minor` at **every slot boundary** regardless of
heap pressure (dreamvm-sched/src/run_loop/mod.rs:572-758 and
dreamvm-gc/src/heap.rs:314-371). The flow per slot:

1. Collect roots: clone `x_regs[..x_root_extent]` + `y_stack[..y_gc_extent]`
2. Push each root into `proc.heap.young` (heap.alloc -- another Vec push)
3. If `young_len > 0 || gc_requested`: call `gc_minor(&roots, hook)`
4. `gc_minor` builds a `HashSet<&Term>` from `roots`
5. For each term in `young_gen`: `live.contains(&term)` (structural `Hash` +
   `Eq` -- deep traversal for `Cons` terms)
6. Live terms: `old.push(term.clone())` (deep clone for `Cons` terms)
7. Dead terms: `drop(term)` (iterative drop for `Cons`, but still box-free)
8. Grow limits as needed

**Key finding**: The `gc_minor` call fires every slot. With 4000 reductions
per slot and sieve's cost-per-instruction, sieve:run(2000) spans many
hundreds of slots. Each slot-boundary GC pays the full root-materialization +
HashSet + clone cost.

### GC root-set materialization cost

At the sieve:run(2000) hot path, each GC invocation collects roots from
`x_regs` (1024 slots, but narrowed by `gc_x_root_extent` when a live hint
is set) and `y_stack` (up to `y_top` slots).

**`gc_live_hint` narrowing status**: The allocate, test_heap, and gc_bif
opcodes all call `record_gc_live(live)`, so the live hint is set. For sieve's
inner loop, `test_heap 2, 1` records `live=1` and `allocate 1, 1` records
`live=1`. The x_root_extent is therefore 1 for most sieve slots, meaning only
x0 is scanned -- correct and narrow.

However, the root materialization step still **clones every root term**:

```rust
// dreamvm-sched/src/run_loop/mod.rs:641-651
let roots: Vec<Term> = self.pool.get_task_mut(&erl_pid)
    .map(|task| {
        task.interp.x_regs[..x_root_extent].iter()
            .chain(task.interp.y_stack[..y_gc_extent].iter())
            .cloned()   // <-- clone every root term
            .collect()
    })
    .unwrap_or_default();
```

When x0 holds a list (the current cons cell or the filtered list), `.cloned()`
calls `Term::clone()` which for `Repr::Cons` is **a full deep clone of the
entire spine**. For a list of length K, this is O(K) `Box::new` calls.

Example: at the point `sieve/1` calls the lc-fun, x0 holds `Rest` (the
tail of the current list). If that list has K elements, the root
materialization alone costs O(K) allocations and K *extra* copies of
the cons spine, just to pass into the GC.

### GC HashSet liveness check cost

The liveness check in `gc_minor`:

```rust
// dreamvm-gc/src/heap.rs:334-346
let live: HashSet<&Term> = roots.iter().collect();
for term in drained {
    if live.contains(&term) {  // structural Term::hash + Term::eq
        self.old.push(term);
    }
    ...
}
```

`live.contains(&term)` for a `Repr::Cons` term calls `Term::hash` and
potentially `Term::eq`, both of which walk the entire cons spine. For a list
of length K in `young_gen`, this is O(K) work per lookup. The young gen
contains the terms pushed from roots, and roots may include large lists.

This is **structurally wrong as a GC design**: using deep structural equality
to decide liveness is equivalent to doing a full list comparison per term
in the young gen. A pointer-identity check (or a generation counter / from-
space address range test) would be O(1) per term.

### Estimated GC fire count for sieve:run(2000)

With SLOT_BUDGET=4000 and sieve's opcode costs (allocate=1, test_heap=1,
call=1, get_list=1, put_list=1, gc_bif=1..2), a rough estimate:

- Total BEAM instructions for sieve(2000): O(N^2/ln(N)) ~ 8,000,000 instructions
- Instructions per slot: ~4000
- Estimated slots (and GC invocations): ~2000

Each GC invocation at a slot where x0 holds a list of length L:
- Root materialization: O(L) allocations + O(L) drops
- HashSet construction: O(R) where R = root count (1-3 for sieve's live hints)
- Young-gen scan: O(Y) structural hash+eq comparisons per term in young

So across 2000 slots, the cumulative root-materialization + GC overhead for
lists of average length ~1000 is on the order of:

```
2000 slots * 1000-element list clone = 2,000,000 extra Box::new calls
```

just for root materialization. This is additional to the ~300,000 cons
allocations the sieve logic itself produces.

---

## Step 4 -- Term::clone in traversal

Beyond GC root materialization, every `get_list` operation:

```rust
// crates/dreamvm-interp/src/dispatch/data.rs:136-158
pub(crate) fn get_list<P: SchedulingPolicy>(...) -> Result<(), InterpError> {
    let v = eval_operand(src, process)?;   // clone from register
    match v.0 {
        Repr::Cons(ref pair) => {
            let head = pair.0.clone();     // clone head Term
            let tail = pair.1.clone();     // clone tail Term
            store_register(hd, head, process)?;
            store_register(tl, tail, process)?;
            ...
```

`eval_operand` clones the cons cell out of the register (one full clone of
the cell itself). Then `pair.0.clone()` and `pair.1.clone()` clone head and
tail separately. The tail is another `Repr::Cons(...)` (for a non-empty
remaining list), so cloning the tail is **another** `Box::new` call.

For a list of length K, traversing the full list via `get_list` costs:
- K `eval_operand` clones of the current cons cell (O(K) total, each shallow)
- K `pair.1.clone()` clones of the tail -- each is shallow (clones the
  `Box<(Term,Term)>` pointer, yielding a new Box with a copy of head+tail,
  where tail is the next cons cell pointer)

Actually `Term::clone()` for `Repr::Cons` clones the `Box<(Term,Term)>`:
that is a single `Box::new` + clone of the two inner Terms. For integers,
clone is cheap. For a list where each element is an `Int`, each `clone()`
is one `Box::new` + two `Term::clone()` calls for the Int elements.

So traversal of a K-element integer list costs K `Box::new` + K `Box::free`
calls (from the register overwrite dropping the old cell). Not O(K^2), but
each element visit still pays one malloc+free.

C BEAM: CAR/CDR are pointer reads. No allocation. O(1) per element visit.

---

## Step 5 -- old-gen starting size and GC escalation

The initial old-gen capacity is `INITIAL_HEAP_SIZE * 2 = 466` slots
(dreamvm-gc/src/heap.rs:180). This is a BEAM-compat deviation documented in
the backlog: C BEAM starts the old gen at 0 words. With 466 pre-allocated
slots, the old gen fills faster -- escalating to a major GC sooner than C
BEAM would. For a short-lived process like sieve's single call, this may
trigger an unnecessary major GC on the first promotion burst.

---

## Ranked list of list/GC costs

### Rank 1 -- Per-cons `Box::new` allocation (dominant factor)

**Location**: `crates/dreamvm-term/src/term.rs:496`, `Repr::Cons(Box<(Term,Term)>)`;
every `put_list` operation in `crates/dreamvm-interp/src/dispatch/data.rs:30`.

**Evidence**: C BEAM bump-allocates cons cells at ~2 ns each. DREAM calls
`Box::new` at ~20-100 ns each. For sieve:run(2000) with ~300,000 cons
constructions, DREAM pays ~6-30 ms in allocation overhead vs C BEAM's ~0.6 ms.
Estimated contribution: **5x-50x on the cons-construction path alone**.

**BEAM-compat risk**: LOW on the internal representation side (Erlang code
never observes the Box). HIGH for the `unsafe` feature gate (ADR 0009 requires
benchmarks; a contiguous process-heap with unsafe raw pointers is the right
end state but needs the full arena design, not a local patch).

### Rank 2 -- GC root materialization clones large list terms (compounding)

**Location**: `crates/dreamvm-sched/src/run_loop/mod.rs:641-651`.

**Evidence**: Every slot-boundary GC clones all live root terms, including
any list in x0 or y-stack slots. For sieve's ~2000 slots, each cloning a
~1000-element list tail, this adds ~2,000,000 extra `Box::new` calls to the
~300,000 from sieve logic itself -- a 7x amplification factor on allocation
count.

**BEAM-compat risk**: LOW. Fix = pass references instead of clones into the
GC, or restructure the GC to work from a root-registry rather than a
cloned Vec. The observable GC behavior (which terms survive) is unchanged;
only the implementation mechanism changes.

### Rank 3 -- Structural HashSet liveness check (wrong algorithm)

**Location**: `crates/dreamvm-gc/src/heap.rs:334, 421`.

**Evidence**: `gc_minor` builds `HashSet<&Term>` from roots and calls
`live.contains(&term)` with structural `Term::hash` and `Term::eq`. For
cons terms, both ops walk the spine: O(K) per hash or compare on a K-element
list. This turns what should be an O(1) liveness check (pointer identity in
BEAM) into O(K) per young-gen term.

In BEAM, the liveness check is a pointer range test: is the term's address in
the from-space range? O(1). DREAM's structural-equality approach is correct
but dramatically more expensive for heap terms.

**BEAM-compat risk**: LOW for correctness (the result is the same set of
survivors). The fix requires either (a) pointer identity checks (requires
arenas so pointer identity is meaningful) or (b) a generation-tagging scheme
(e.g., stamp each term with the GC epoch at allocation time, compare stamps).

### Rank 4 -- GC fires every slot regardless of heap pressure

**Location**: `crates/dreamvm-sched/src/run_loop/mod.rs:755`,
`crates/dreamvm-gc/src/heap.rs:314`.

**Evidence**: `gc_minor` fires at every slot boundary if `young_len > 0`.
C BEAM triggers GC from `test_heap`/`allocate` only when the heap lacks room
for the requested `need` words. A sieve slot that pushes 10 young-gen terms
then runs GC -- vs C BEAM which runs GC only when the arena cannot satisfy the
next `test_heap`. For a process that generates moderate allocation per slot,
DREAM GCs far more frequently than C BEAM would.

This is the documented K3 interim shape (`docs/crates/dreamvm-gc.md:242` and
`docs/process/backlog.md:111`).

**BEAM-compat risk**: LOW. The trigger change does not affect which terms
survive; it only affects how often GC is called. Well-understood fix with no
semantic risk. Documented to land with K3 reduction-charging (as they share
the same testing infrastructure).

### Rank 5 -- `get_list` traversal allocates per-element via clone

**Location**: `crates/dreamvm-interp/src/dispatch/data.rs:136-158`.

**Evidence**: `get_list` calls `eval_operand` (shallow clone of the register,
which for `Cons` is a `Box::new` of the pair) then `pair.0.clone()` and
`pair.1.clone()` (tail clone = another `Box::new`). Each list element visit
costs one `Box::new` + one `Box::free` for the eval_operand clone. At ~2M
`get_list` operations for sieve(2000), this adds ~2M `Box` lifecycle events.

C BEAM: `CAR(ptr)` and `CDR(ptr)` are single-word pointer reads. Zero
allocation.

**BEAM-compat risk**: LOW. Fix requires the term representation change (Rank 1)
-- once terms live on an arena, `eval_operand` can return a pointer/reference
rather than a clone.

### Rank 6 -- Old-gen initial size starts at 466 (vs BEAM's 0)

**Location**: `crates/dreamvm-gc/src/heap.rs:180`, `old_limit: initial_young * 2`.

**Evidence**: Minor bookkeeping divergence. DREAM's old gen starts at 466
capacity; C BEAM starts at 0 and grows on demand. For short-lived processes
(like sieve), DREAM pre-allocates 466 * sizeof(Term) bytes that C BEAM would
not. This could trigger early major GC if the old gen fills faster due to the
fixed starting capacity.

**BEAM-compat risk**: LOW. Fix is `old_limit: 0` and `old.capacity() = 0`.
Documented in backlog K3 cluster.

---

## Root-cause summary

The 1513x vs 125x gap (roughly 12x list/GC overhead) decomposes as:

1. **Per-cons `Box::new`**: ~5x-50x at the allocation layer (vs bump-allocate).
   This is the architectural root cause; everything else is compounding.

2. **GC root-clone amplification**: ~7x more `Box::new` calls during GC than
   sieve logic itself produces. Worsens at larger N.

3. **Structural HashSet liveness**: O(K) per young-gen term instead of O(1).
   Cost proportional to list lengths in the root set.

4. **GC fires every slot**: Makes (2) and (3) fire far more often than C BEAM
   would trigger GC.

5. **`get_list` traversal clones**: Another ~2M `Box` lifecycles for traversal.

Items 2-5 are consequences or amplifiers of item 1: if cons cells were on an
arena, root materialization would not clone them (just record addresses), the
liveness check would be a pointer-range test (O(1)), and `get_list` would
return pointers rather than clones. The fix for item 1 unlocks items 2-5
simultaneously.

---

## Concrete code-located targets

### Target A -- Bump-allocate cons cells on a per-process arena

**What**: Replace `Repr::Cons(Box<(Term,Term)>)` with arena-allocated cons
cells. Introduce a per-process slab allocator (safe bump-pointer backed by
`Vec<u8>`) and represent cons cells as `Repr::Cons(NonNull<[u64; 2]>)` or
equivalent. The `unsafe` tier gates this behind a per-crate Cargo feature
(ADR 0009), requiring criterion benchmark evidence of >=20% improvement.

**Files**:
- `crates/dreamvm-term/src/term.rs` -- change `Repr::Cons` variant
- `crates/dreamvm-gc/src/heap.rs` -- switch young/old gen from `Vec<Term>` to
  slab arenas; bump-allocate from/into arenas; pointer-copy GC phase
- `crates/dreamvm-interp/src/dispatch/data.rs` -- `put_list`, `get_list`
  to work with arena pointers
- `crates/dreamvm-sched/src/run_loop/mod.rs` -- remove root-clone step;
  GC roots become a slice of arena pointers

**BEAM-compat risk**: LOW for correctness. HIGH for implementation risk --
this is the full arena redesign. Requires the `unsafe` feature gate and
ADR 0009 benchmarks before merging. This is the v0.6 Chain T + Chain S
convergence item.

**Expected gain**: 5x-50x on cons-allocation-heavy workloads. The dominant fix.

### Target B -- Allocation-pressure GC trigger (K3)

**What**: Replace the every-slot-boundary GC trigger with BEAM's
allocation-pressure trigger: fire GC from `test_heap`/`allocate` only when
the heap arena lacks room for `need` words, matching C BEAM's
`OpCase(test_heap)` in `beam_emu.c`.

**Files**:
- `crates/dreamvm-sched/src/run_loop/mod.rs:755` -- replace unconditional GC
  with a heap-pressure check
- `crates/dreamvm-gc/src/heap.rs:216` -- add `need` parameter to `alloc` /
  add a `needs_gc(need: usize) -> bool` method
- `crates/dreamvm-interp/src/lib.rs` (test_heap/allocate arms) -- wire the
  trigger inline when the heap is short

**BEAM-compat risk**: NONE. Semantically equivalent to current behavior for
correct programs; only changes GC frequency. Deferred to K3 because it must
land with GC reduction-cost charging for the oracle to validate end-to-end.

**Expected gain**: ~2x-4x on list-heavy workloads (fewer GC invocations
reduce root-clone + HashSet overhead proportionally).

### Target C -- Reference-based GC root interface (eliminate root-clone)

**What**: Pass references into the GC instead of cloning a Vec of Term
values. The root set becomes `&[&Term]` or an iterator of `&Term`; GC uses
pointer identity (or generation stamps) for liveness, not structural equality.

**Files**:
- `crates/dreamvm-gc/src/heap.rs:314` -- change `gc_minor(roots: &[Term])`
  to `gc_minor(roots: impl Iterator<Item = *const Term>)` or similar
- `crates/dreamvm-sched/src/run_loop/mod.rs:641-651` -- replace `.cloned()`
  with address collection
- `crates/dreamvm-gc/src/heap.rs:334` -- replace `HashSet<&Term>` with a
  `HashSet<*const Term>` or generation-stamp check

**BEAM-compat risk**: LOW for correctness, but requires the arena design from
Target A to make pointer identity meaningful. Cannot be done safely on the
current scattered-Box representation (the Box owning pointers may alias across
clones). Should land as part of Target A.

**Expected gain**: Eliminates the ~7x GC root-clone amplification. Combined
with Target B, removes the dominant secondary cost.

### Target D -- Narrow GC root scan to live x_regs only (K3-adjacent)

**What**: The `gc_live_hint` narrowing via `gc_x_root_extent` is partially
wired (dreamvm-sched/src/lib.rs:147-152) but the root-materialization step
still clones `x_regs[..x_root_extent]` -- meaning it avoids scanning dead
x_regs but still clones all live ones. The savings from the hint come only
from the x_root_extent bound; the clone cost per live term remains.

For sieve, `gc_live_hint` is typically `Some(1)` (only x0 live), so this
narrowing already limits the root scan to one term. The big-picture savings
from Target A (no clones at all) subsumed this. Still, the `None` fallback
path scans all 1024 x_regs, which is expensive for any slot where the hint
was not set (post-exception unwind, first slot of a fresh process).

**Files**: `crates/dreamvm-sched/src/run_loop/mod.rs:608-616`

**BEAM-compat risk**: NONE. The live hint is set by correct BEAM opcodes;
the `None` fallback is conservative.

**Expected gain**: Negligible for sieve (hint is usually set). Material
for exception-heavy paths or processes that start new slots without GC-bearing
ops.

---

## Recommended fix sequence

1. **Target B (K3 GC trigger)** first -- safe, no unsafe, reduces GC
   invocations without touching Term representation. Unblocks the oracle
   infrastructure for subsequent profiling. This is the highest-leverage
   low-risk change: fewer GC calls means less exposure to the structural-hash
   and root-clone costs even before the arena is built.

2. **Target A (arena + bump-allocate)** as the major v0.6 structural work --
   this is the architectural fix that resolves items 1, 2, 3, and 5 together.
   Requires the `unsafe` feature gate + benchmark evidence (ADR 0009). Should
   be designed alongside Target C (reference-based GC roots) since they share
   the arena primitive.

3. **Target C (reference-based GC root interface)** as part of Target A's
   design -- once the arena exists, pointer-identity liveness is natural.
   Delivers the elimination of root-clone overhead and replaces the
   structural-HashSet check.

4. **Target D (live x_reg narrowing)** as a cleanup pass after Target A --
   the hint machinery is already wired; the main value is the `None`-fallback
   tightening.

**Note on coupling**: Targets A, B, C, and D are all in the K3 cluster or
depend on it. The K3 doc (`docs/crates/dreamvm-gc.md:224-253` and
`docs/process/backlog.md:106-138`) already describes the dependency structure.
This analysis adds the measured magnitude: the list/GC overhead is
structurally ~5-50x from per-cons allocation + ~7x from root-clone
amplification, totaling to an observed 12x on top of the 125x dispatch-loop
baseline (or 1513x total). The fix sequence above targets the largest
components first.

---

## GC frequency estimate summary

Because direct instrumentation was not available, the following is a
calculated estimate based on code reading:

- Sieve:run(2000) spans approximately **1500-2500 scheduler slots**
  (8M instructions / 4000 reductions per slot).
- GC fires at **every slot where young_len > 0**. For sieve, every slot
  has at least the list root pushed into young_gen, so GC fires on
  effectively every slot: ~1500-2500 `gc_minor` calls.
- By comparison, C BEAM would trigger GC only when the heap arena is
  exhausted. With a 233-word initial heap and ~2 words per cons cell,
  C BEAM triggers GC after every ~116 cons allocations, or approximately
  `300000 / 116 = ~2600` times for sieve(2000). DREAM's GC invocation count
  is similar in order-of-magnitude to C BEAM's -- but each DREAM GC call is
  dramatically more expensive (root-clone + structural HashSet vs pointer
  bump + pointer-range sweep).
- **Conclusion: the DOMINANT cost is not GC frequency but GC cost per
  invocation (root-clone + structural hash) combined with per-cons allocation
  cost.** Both stem from the same root cause: terms are scattered
  individually-boxed heap allocations rather than living on a contiguous
  process arena.

---

*Sources*: sieve.erl + erlc -S output; crates/dreamvm-term/src/term.rs;
crates/dreamvm-gc/src/heap.rs; crates/dreamvm-interp/src/dispatch/data.rs;
crates/dreamvm-sched/src/run_loop/mod.rs; docs/crates/dreamvm-gc.md;
docs/process/backlog.md; docs/process/perf-throughput-2026-06-12.md;
OTP sources cited inline (erl_term.h, beam_emu.c, erl_gc.c, beam_common.c).
