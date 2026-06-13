# C4 cons-cell copying collector -- the GC-spine perf lever

Status: IN PROGRESS. S0 (rootset), S1 (copy-into seam), **S2 (the isolated
Cheney kernel -- `Region` / `evacuate` / the two-cursor scan / `bulk_reclaim`,
behind `unsafe-arena`, Miri-gated, NOT yet wired)**, **S3a (the scheduler
arena seam -- each `ProcessHeap` owns a per-process young `Region`, the scheduler
sets/clears the `current_arena` thread-local on context-IN/OUT; SAFE + INERT
with the flip OFF)**, and **S3a' (the slot-stable-arena prerequisite -- the
young `Region` is now `Box<Region>` so its address survives a `ProcessTable`
rehash / a `Process` move; section 8.1 option B) are LANDED**. **S3b (the atomic
cons-ownership flip + boxed-trace reclamation) remains DEFERRED, but the section-8.1
blocker is now CLEARED**: option B landed and is verified -- a rehash-survival
test (`dreamvm-process::boxed_young_region_survives_table_rehash`) proves the
installed `*mut Region` is unchanged across a forced `HashMap` rehash (and
deref-checks the pointee via `dreamvm_gc::region_is_empty_via_ptr`); the same
test fails by construction with an inline `Region` (the address moves), so the
`Box` is load-bearing, not cosmetic. What blocks the flip *now* is no longer a
correctness contradiction -- it is the remaining scope: the flip is an
indivisible heap-model rewrite (findings 1-3 below), and its `cons_alloc`-bumps-
the-`Region` step hits a fresh layering seam (`cons_alloc` is layer-4
`dreamvm-term`, which cannot name the layer-6 `dreamvm-gc::Region`). See section
8.1's "Remaining scope" addendum. The collector stays gated (default OFF,
S2-isolated); no unsound flip has landed -- S3a/S3a' are behaviour-identical (the
per-process `Region` is allocated but unused; the RAII cons path is unchanged).
The enabling representation (N3 step 4, ADR 0013)
and the allocation substrate (the C4 slab pool, default-on) are both LANDED;
this doc specifies the collection half -- the whole-VM ownership flip
from RAII-owned cons cells to a GC-owned young heap with a real reachability
trace. It is the deferred follow-on `docs/design/c4-cons-arena.md` section 7
names ("the genuine copying-GC milestone ... its own ADR amendment").
Date: 2026-06-13
Governs: ADR 0013's C4 follow-on; amends ADR 0009 (the gc-arena perf gate) and
ADR 0008 (the GC's correctness model becomes a reachability trace, a
differential-gated change). Read `c4-cons-arena.md` first; this extends it.
Audience: the implementor who builds the copying collector. Read end-to-end
before touching `dreamvm-gc`, `dreamvm-term`, or the message-copy path.

---

## 0. Where we are, and the one residual this attacks

Three levers were named in ADR 0013; two are banked:

- **Memory + dispatch (N3, LANDED).** `Term` is a tagged `u64`
  (`crates/dreamvm-term/src/tagged.rs`): immediate small int (`0b010`), nil /
  non_value (`0b110`), cons is a `0b001`-tagged `*mut ConsCell`, everything
  else is a `0b000`-tagged `*mut Boxed`. `size_of::<Term>() == 8`.
- **Cons allocation (C4 slab pool, LANDED + DEFAULT ON).** `cons_alloc` /
  `cons_take` hand cells out of a thread-local slab pool with an intrusive
  free-list (`crates/dreamvm-term/src/cons_pool.rs`) instead of a per-cons
  `Box`. Sieve N=2000 went **2.21x** (516 ms -> 233 ms) by eliminating the
  per-cons `malloc`/`free` round-trip. The slab storage is `Arc`-owned and
  live-cell-counted so a cell outlives its allocating thread soundly
  (`c4-cons-arena.md` section 9).

What the slab pool did **not** attack is the residual the profiles isolate:
the **GC spine traversal**. Sieve is still ~510x vs C BEAM, ring ~85x. The
cost is now structural, in `dreamvm-gc`:

> `ProcessHeap` (`crates/dreamvm-gc/src/heap.rs`) is a `Vec<Term>` that, on
> every minor GC, builds a `HashSet<&Term>` over the roots (structural `=:=`
> hashing -- which **walks every cons spine** to hash a list), then tests each
> young term with `live.contains(&term)` (another full structural `=:=` per
> candidate). Liveness is **O(spine length) per term**, not O(1). The roots
> themselves are produced by **deep-cloning** the live `x_regs` + `y_stack`
> into a fresh `Vec<Term>` (`crates/dreamvm-sched/src/run_loop/mod.rs:1061`),
> which deep-clones every live list spine on every collection.

This is exactly what OTP's copying collector does *not* do. OTP's minor GC is a
**Cheney scan**: it copies live cells from the young heap (from-space) to a
to-space by following pointers from a small rootset, forwarding each pointer as
it goes; liveness is "did the trace reach this cell," an O(live) graph walk with
O(1) per-cell work, and a dead cell is never visited at all -- its memory is
reclaimed in bulk when from-space is discarded. There is no structural
equality, no per-term hash, no spine deep-clone.

This document is the design for that: replace DREAM's structural-`=:=` liveness
and RAII cons ownership with a real reachability-tracing copying collector that
owns the young cons heap.

### The scope boundary (read this before estimating)

This collector owns **cons cells** -- the `0b001`-tagged pointers, the slab
pool's substrate. It does **not** move boxed payloads (`0b000`: tuples, maps,
binaries, bignums, funs, refs, pids, ports). Those keep their current
RAII-`Box` ownership and their `Clone`/`Drop`. The justification is in section
4.4; the short version is that cons cells are the measured spine cost (sieve,
ring, every list-heavy workload) and the only variant the slab pool already
made arena-resident, while boxed payloads are individually `Box`-owned, do not
form deep spines on the hot path, and dragging them into a moving heap is a
much larger blast radius for a much smaller win. Boxed payloads are traced as
intermediate nodes (the collector follows a tuple's elements to find cons cells
inside) but are not themselves relocated. This is a deliberate hybrid:
**moving young heap for cons, non-moving RAII for boxed**, mirroring how OTP
treats off-heap binaries (ProcBin) as non-moving while the heap proper moves.

---

## 1. The ownership flip (RAII -> GC-owned)

### 1.1 Today: `Term` owns its cons subtree

A `Term` whose word is `0b001`-tagged owns the `ConsCell` it points at. The
ownership contract lives entirely in `dreamvm-term`:

- `Term::cons(head, tail)` calls `cons_alloc` -> `cons_pool::alloc_cell`,
  handing out a slab slot and writing head/tail into it. The resulting `Term`
  **owns** that cell.
- `Term::Drop` -> `tagged::drop_word` walks the spine iteratively, calling
  `cons_take` -> `cons_pool::free_cell` on each cell, returning each 16-byte
  slot to the free-list. **Drop frees.**
- `Term::Clone` -> `tagged::clone_word` rebuilds the spine: a fresh
  `cons_alloc` per cell, deep-cloning each head. **Clone allocates a fresh,
  independent spine.**

Every copy of a list is a physically distinct spine; every drop frees its own
spine; there is no sharing, no forwarding, no reachability question. The slab
pool changed *where* the 16 bytes come from but preserved this contract
byte-for-byte (`c4-cons-arena.md` section 3.1).

### 1.2 After: the young heap owns cons memory; Drop is a no-op for cons

The copying collector inverts this. Cons cells are allocated into a
**per-process young cons heap** owned by `ProcessHeap`. The collector frees
them in bulk at GC time by discarding dead from-space regions. Consequently:

- **`Term`'s cons `Drop` becomes a no-op.** A cons `Term` going out of scope on
  the interpreter stack must NOT free its cell -- the cell is owned by the
  young heap and may still be reachable from another root (the whole point of a
  tracing GC is that liveness is a global property, not a local one). `drop_word`
  for a `0b001` word does nothing; the cell is reclaimed by the next collection
  if unreachable, retained if reachable.
- **`Term`'s cons `Clone` becomes a word copy** (a true `Copy`-like duplicate of
  the tagged pointer), NOT a spine rebuild. Two `Term` values pointing at the
  same cons cell is now the normal, intended state -- it is how the interpreter
  moves a list from one register to another without allocating. The cell is
  shared; the GC's trace decides its lifetime. (This is the single largest
  hot-path win after the slab pool: `clone_word`'s iterative collect-heads-
  then-fold spine rebuild -- a full allocation pass per list copy -- collapses
  to a register move. It is the `list/GC doc rank 1-3` lever ADR 0013 names.)
- **`Term::cons` allocates into the current process's young heap**, not a
  thread-local pool keyed only by thread. (Section 5 handles the "no
  `&ProcessHeap` in scope at `Term::cons`" problem the slab pool dodged with a
  thread-local; the collector cannot dodge it, because allocation must bump the
  *process's* heap so the collector knows from-space's bounds.)

### 1.3 Who owns the arena: `ProcessHeap` becomes the owner

The young cons heap is a field of `ProcessHeap` (layer 6, `dreamvm-gc`). It is
the from-space/to-space pair of slab-backed regions. `ProcessHeap` already is
the per-process, `Send + !Sync`, scheduler-thread-exclusive structure
(`heap.rs` doc: "owned and accessed exclusively by the process's scheduler
thread"); it is the correct owner. The boxed-payload `Vec<Term>` generational
bookkeeping that `ProcessHeap` holds today is **retained for boxed terms**
(section 4.4) and **replaced for cons** by the young/old cons-heap regions.

### 1.4 The migration: RAII and GC-owned cannot both be live

This is a flag-day flip for the cons variant, and it cannot be feature-gated as
a runtime swap the way the slab pool was. The reason is the same one ADR 0013
section 4 gives for why the narrow `Term` could not be a dual-maintained
feature gate: `Drop`-frees and GC-frees are **mutually exclusive ownership
disciplines for the same memory**. If cons `Drop` is a no-op (GC owns) but some
code path still expects `Drop` to free (RAII), you leak; if cons `Drop` frees
(RAII) but the GC also reclaims from-space (GC owns), you double-free. There is
no word-level `cfg` that makes both contracts hold at once for the same running
VM. So the flip is atomic *within the cons-ownership axis* -- but section 8
shows how to stage the surrounding work so the atomic flip touches the smallest
possible surface and lands green.

The safe-`Box` opt-out (`safe-cons-box`) and the pool path both keep RAII; the
collector is a **third** cons strategy. The honest posture (section 4.5): the
collector becomes the canonical cons path, RAII-`Box` and the slab pool remain
as the `safe-cons-box` *non-collecting* opt-out for the audited-unsafe-off
build, and the collector is the default once its differential + Miri gates are
green. We do **not** dual-maintain three; the slab pool *is* the collector's
allocation substrate (section 6), so "pool" and "collector" share all the
allocation machinery and differ only in the free discipline (free-list recycle
vs. bulk from-space discard).

---

## 2. The reachability trace (replacing structural `=:=` liveness)

### 2.1 The rootset

OTP's `setup_rootset` (`erl_gc.c:2585`) is the authority. It collects, as
pointer+length spans:

- the process stack (`p->stop` .. `STACK_START`),
- the process dictionary (`ERTS_PD_START` .. `ERTS_PD_SIZE`),
- the argument/X registers (`objv`, `nobj`),
- `seq_trace_token`, `group_leader`, `parent`, `fvalue` (exit reason),
  `ftrace` (stacktrace), the receive-marker block,
- any NIF/BIF saved arguments,
- the on-heap message queue (when not off-heap-msgq).

DREAM's equivalent rootset, by source location (from the boundary map):

| OTP root | DREAM root | location |
|----------|-----------|----------|
| X registers (`objv`) | `interp.x_regs: Vec<Term>` | `dreamvm-interp/src/lib.rs:1431` |
| process stack (`p->stop`) | `interp.y_stack: Vec<Term>` + `call_stack` frames | `lib.rs:1438`, `:1453` |
| process dictionary | `interp.pdict: Vec<(Term, Term)>` | `lib.rs:1567` |
| on-heap message queue | `mailbox.queue: VecDeque<Term>` | `dreamvm-mailbox/src/lib.rs` |
| `seq_trace_token`, `fvalue`, `ftrace`, `group_leader`, `parent` | the per-process fields holding those terms | `dreamvm-interp` / `dreamvm-process` |

The current root-gathering at `run_loop/mod.rs:1061` already enumerates
`x_regs[..x_root_extent]` and `y_stack[..y_gc_extent]`; it must be **extended**
to the full set above (pdict, mailbox, the seq_trace/exit/stacktrace/GL/parent
fields) -- the current set is incomplete because structural `=:=` liveness
masked the gap (a term reachable only from the mailbox happened to also be
register-equal to a root often enough that the omission did not surface; a
tracing collector makes the omission a use-after-free, so the rootset MUST be
complete and is now a correctness invariant, not an optimization). This
completeness is itself differential-gated (section 7).

The critical change in *kind*: roots are no longer **cloned by value** into a
`Vec<Term>` (the deep-spine-clone cost). They are passed as **`&mut` slots**
(or a list of `*mut Term` slot addresses) so the collector can **rewrite the
tagged cons pointer in place** after it relocates the cell -- the forwarding
step. A root is a *mutable location holding a `Term` word*, exactly as OTP's
`Roots{ v: Eterm*, sz }` is a pointer into the live register/stack array, not a
copy of it.

### 2.2 The Cheney scan (minor GC)

Mirrors `do_minor` / `minor_collection` (`erl_gc.c:1367`, `:1608`) with the
from/to-space split:

1. **Spaces.** The young cons heap is the **from-space**. Allocate a fresh
   **to-space** (a new slab region from the pool substrate, section 6). A
   scan cursor and an alloc cursor both start at to-space base (the classic
   two-cursor Cheney invariant: `[base, scan)` is fully processed, `[scan,
   alloc)` is copied-but-unscanned, `[alloc, end)` is free).

2. **Evacuate roots.** For each root slot (the `&mut Term` locations from 2.1),
   if the word is a `0b001` cons pointer into **from-space**, `evacuate` it
   (step 4) and **rewrite the slot** with the new to-space pointer. If it is a
   `0b000` boxed pointer, recurse into the payload's contained `Term`s looking
   for cons pointers (section 4.4 -- boxed payloads are scanned, not moved, so
   their *internal* cons `Term`s are evacuated and rewritten in place inside the
   still-RAII-owned box). Immediates (small/nil/atom-in-box, etc.) are skipped.

3. **Scan to-space.** While `scan < alloc`: read the cell at `scan` (now a live
   to-space `ConsCell`); for its `head` and `tail` words, apply the same
   evacuate-and-rewrite as a root slot; advance `scan` by one cell. This is the
   Cheney loop -- it discovers the transitive closure of cons cells reachable
   from roots, copying each exactly once.

4. **`evacuate(from_ptr) -> to_ptr`** (the `MOVE_CONS` analogue,
   `erl_gc.c` `MOVE_CONS`):
   - If `from_ptr`'s cell carries a **forwarding mark** (already copied this
     cycle), return the stored forwarding pointer (this is how sharing and
     cycles are handled -- a cell reached twice is copied once). See 2.3 for
     how the mark is stored without a header word.
   - Else: bump-allocate a cell in to-space at `alloc`, `ptr::copy` the 16
     bytes (head+tail words) from `from_ptr` to it, advance `alloc`, write the
     forwarding mark + pointer into the *from-space* cell, and return the
     to-space pointer.

5. **Promotion (generational).** A cell that survives is copied to the young
   to-space on a minor GC; OTP promotes to the old generation after surviving
   (the high-water-mark / `OLD_HEAP` test). DREAM's generational split is
   preserved: minor GC copies young-from-space survivors into the **old cons
   region** (promotion) the same way `do_minor` copies into `OLD_HEAP` when the
   cell is below the high-water mark, or into the new young heap otherwise. The
   old region is collected only on major GC (section 2.4). The existing
   `ProcessHeap` generational policy (`minor_gc_count`, `max_minor_gcs`,
   `young_limit` / `old_limit`, the OTP `heap_sizes[]` growth table) is
   **retained verbatim** -- it already mirrors `erl_gc.c:265-291` and the
   `process_info(heap_size)` observability depends on it. Only the *mechanism*
   under it changes (Cheney copy vs. `Vec` structural filter); the *sizes and
   triggers* stay byte-identical so `process_info` stays in lockstep with C
   BEAM.

6. **Reclaim from-space.** After the scan completes, every still-live cell is in
   to-space (or promoted to old); from-space holds only dead cells (never
   visited) and the forwarding shadows of live ones. **Discard from-space
   wholesale** -- return its slabs to the pool substrate's free pool (section
   6). No per-cell free, no free-list threading: the dead cells' memory is
   reclaimed in one bulk operation. This is the GC-spine win: dead cells cost
   *zero* per-cell work.

7. **Drop hook for dead boxed payloads.** Dead cons cells own nothing that
   needs a hook (their head/tail are just words; a head that was a `0b000`
   boxed resource is reached-or-not by the trace -- if unreached, the box must
   be dropped to fire its `ResourceDropHook`). Section 4.4 details the boxed
   reclamation: the collector must still visit the *boxed* generational `Vec`
   and run the existing structural-or-mark liveness for boxed terms so
   resources, sockets, and ports get their close hook. The cons trace and the
   boxed reclamation run in the same GC pass; the cons trace's set of reached
   boxed pointers is the boxed liveness oracle (replacing the `=:=` HashSet for
   boxed too, eventually -- but boxed liveness can stay structural in the first
   collector cut without correctness risk, section 8).

### 2.3 Pointer fixup: how the `0b001` tag survives a copy, and the forwarding mark

This is the subtlest correctness point and the one the brief flags. Two
distinct relocations happen:

**(a) Rewriting a slot's tagged pointer after the cell moves.** When `evacuate`
returns a to-space `*mut ConsCell`, the root/scan slot must be rewritten with a
*re-tagged* word: `(to_ptr.expose_provenance() as u64) | TAG_CONS`. This is the
**identical idiom** `cons_alloc` already uses (`tagged.rs:295-298`):
`expose_provenance()` at the new allocation, OR in `TAG_CONS`. The provenance
of the *new* (to-space) cell is freshly exposed at copy time, so the later
deref of the rewritten slot via `cons_ptr` -> `with_exposed_provenance_mut`
(`tagged.rs:259`) is sound -- exactly as it is for a freshly `cons_alloc`'d
cell today. **The tag survives because we never copy the *word*; we copy the
*cell* and synthesize a fresh tagged word from the new pointer.** A naive
`memcpy` of the tagged `u64` itself would carry from-space provenance into a
to-space-addressed word and be a Miri-flagged provenance violation; the design
forbids it -- pointers are always re-derived from the live to-space pointer,
never bit-copied across the relocation.

**(b) Storing the forwarding mark in the from-space cell.** OTP marks a moved
cell by overwriting its first word with a tagged "moved" pointer
(`IS_MOVED_CONS` / `ptr_val` of the CAR becomes the forwarding address with a
distinguishing tag). DREAM has no spare header word in a 16-byte `ConsCell`
(both words are `Term`s), so the forwarding mark reuses the **`head` word**:
after copying, write the from-space cell's `head` to a sentinel-tagged
forwarding word and its `tail` to the to-space address. The sentinel uses one
of the **reserved primary tags** (`0b011`/`0b100`/`0b101`/`0b111`, currently
unused per `tagged.rs:26`) -- reserve `0b111` as `TAG_MOVED` for the GC's
internal use. `evacuate` checks `head_word & TAG_MASK == TAG_MOVED` first; if
set, the forwarding pointer is recovered from the `tail` word
(`with_exposed_provenance_mut`). This exactly mirrors OTP's "the CAR holds the
moved marker, follow it" (`IS_MOVED_CONS`, `erl_gc.c`), adapted to DREAM's
tag space. `TAG_MOVED` is **never observable** outside a GC pass -- it lives
only in from-space between a cell's evacuation and from-space's bulk discard,
and `classify` panics on it (`tagged.rs:211`) so any leak into interpreter-
visible state fails loud (resilience.md: a corrupted discriminant is a DREAM
bug, panic-worthy).

The from-space cell's original head/tail `Term`s: the `head` is overwritten by
the mark, the `tail` by the forwarding pointer. Their *payloads* are NOT
dropped here -- a cons cell's head/tail are bare `Term` words; if the head was
a `0b000` boxed term, that box is owned via the boxed generational `Vec`
(section 4.4), not via the cons cell, so overwriting the word does not leak it.
(This is why the hybrid split matters: if cons cells owned their boxed heads via
`Drop`, overwriting the head word during forwarding would leak the box. Because
boxed ownership is separate, the cons trace can scribble forwarding marks freely.)

### 2.4 Major GC

Mirrors `major_collection` (`erl_gc.c:1824`): both young and old cons regions
become from-space, a single fresh to-space is allocated, the same root-evacuate
+ Cheney-scan runs over the union, survivors land in a compacted old region,
both from-spaces are discarded. The existing `gc_major_inner` shrink/grow
policy (`heap.rs:429`, the `adjust_after_fullsweep` port at `erl_gc.c:2031`) is
retained for sizing; the mechanism is the Cheney scan instead of the `Vec`
filter.

---

## 3. The cross-boundary ownership decisions

Cons memory is now per-process and GC-owned. Every place a `Term` crosses a
process/heap boundary must **copy cons cells into the target's arena** rather
than share a pointer into another process's (collectable, relocatable) young
heap. The boundary map established that DREAM **already copies** at every one of
these boundaries today (the RAII `Clone` deep-copies the spine). The collector
*keeps that copy* but changes its target: the copy must land in the
**destination heap's arena**, not in an anonymous thread-local pool.

### 3.1 Message send -- the copying send (OTP's `copy_struct`)

`bif_send` -> `route_send` -> `deliver_send` -> `push_with_token`
(`dreamvm-bif-erlang/src/process.rs:833`, `dreamvm-process/src/table.rs:1024`,
`:1792`) already `msg.clone()`s into the receiver's mailbox. Under the
collector this clone must become a **copy-into-receiver-arena**: the cons
spine of the message is allocated in the **receiver's** young cons heap, not
the sender's. This is precisely OTP's `copy_struct` (the size-then-copy that
`erts_send_message` runs): a message is flattened into the receiver's heap so
the sender can GC its own heap independently.

Mechanism: a `Term::copy_into(&mut dest_heap) -> Term` that deep-copies cons
cells into `dest_heap`'s young arena (boxed payloads clone as they do today --
they are not arena-resident). The mailbox stores the receiver-arena-resident
`Term`. **Mailbox messages are roots** (section 2.1) so the receiver's GC keeps
them alive until received. The current `VecDeque<Term>` mailbox storage is
unchanged in shape; only the arena the contained cons cells live in changes.

Cross-scheduler send (`try_route_cross_sched`, `table.rs:1307`) is the case the
slab pool's cross-thread free path foreshadowed: the message is `clone()`d into
a `CrossSchedSignal` and shipped to the sibling scheduler. Under the collector,
the cons cells in that in-flight signal are **not yet in any process's arena** --
they are a transient owned copy. The cleanest model (and the one that avoids a
cross-arena pointer entirely): the cross-sched signal carries the message in a
**heap-independent owned form** -- either an ETF-encoded byte buffer (OTP does
exactly this for true inter-node sends) or a transient `Box`-RAII cons copy
(the `safe-cons-box` representation, which is heap-independent by construction).
The receiver scheduler then `copy_into`s it to the target process's arena on
delivery. Recommendation: **transient `Box`-RAII copy for intra-node
cross-scheduler, ETF for inter-node** -- the `Box` copy reuses the existing
heap-free cons representation and sidesteps an encode/decode round-trip for the
common intra-node case.

### 3.2 ETF (term_to_binary / binary_to_term)

`term_to_binary` takes `&Term` and **reads** it (`dreamvm-etf/src/codec.rs:613`,
read-only borrow). Reading a cons spine from the arena is unchanged -- the
encoder walks `cons_ref` borrows; it never frees or relocates. The only
constraint: **a GC must not run mid-encode** and relocate cells out from under
the encoder. Since GC is per-process, synchronous, and runs only at slot
boundaries (`run_loop/mod.rs`), and `term_to_binary` runs to completion inside a
BIF without yielding, this holds by construction -- but it becomes a documented
invariant: **no cons-relocating GC point inside a borrow-walk of the arena.**
`binary_to_term` (`codec.rs:655`) allocates fresh terms; under the collector
those allocations land in the **current process's young arena** (the process
running the BIF), via the normal `Term::cons` path -- no change needed beyond
the arena-aware allocation seam (section 5).

### 3.3 ETS, persistent_term, process dictionary

ETS stores `Term` by value and clones in/out (`dreamvm-ets/src/table.rs:569`,
`:628`); persistent_term likewise (`store.rs:202`/`:237`); pdict is a
`Vec<(Term, Term)>` (`lib.rs:1567`). These split two ways:

- **ETS and persistent_term are off-heap** w.r.t. the process's collectable
  arena -- they outlive any single process's GC and are not per-process. A cons
  cell stored in ETS must **not** point into a process's young arena (the GC
  would relocate or reclaim it out from under the table). They store the
  **heap-independent `Box`-RAII cons representation** (the `safe-cons-box`
  form): `ets:insert` `copy_into`s the term into a table-owned, GC-independent
  allocation; `ets:lookup` `copy_into`s it back into the looking-up process's
  arena. This mirrors OTP exactly: ETS tables have their own allocator
  (`erts_db_alloc`), terms are `copy_struct`'d in on insert and out on lookup,
  and the table is never scanned by a process GC. The `Box`-RAII representation
  is the natural "table-owned, not arena-resident" form -- it already exists as
  the `safe-cons-box` path, so the table storage reuses it.
- **pdict is on-heap in OTP** (it is in `setup_rootset`, `erl_gc.c:2603`), so
  pdict is a **root**, not off-heap: its cons cells live in the process's arena
  and are traced. The current `Vec<(Term, Term)>` shape is kept; the contained
  `Term`s' cons cells are arena-resident and the pdict slots join the rootset
  (section 2.1).

So: **ETS + persistent_term = table-owned `Box`-RAII (copy in/out); pdict =
arena-resident root.** This matches OTP's on-heap-pdict / off-heap-ETS split
precisely.

### 3.4 Binaries and large terms

Boxed binaries (`Boxed::Binary(Vec<u8>)`) and `BitBinary` (Arc-backed) are
**not** cons cells; they keep RAII-`Box` ownership (section 4.4) and are not
relocated. OTP's ProcBin (large ref-counted binaries) are similarly off-heap
and non-moving; DREAM's Arc-backed `BitBinary` / `Resource` are the analogue
and need no copying-collector change -- the collector traces *through* a binary-
holding tuple to find cons cells but leaves the binary box where it is.

---

## 4. The unsafe + provenance discipline (ADR 0009 + ADR 0013 section 4)

### 4.1 Where the unsafe lives

The collector's unsafe is the **to-space allocation + the cell copy + the
forwarding-mark read/write + the pointer re-derivation**. Per ADR 0013 section
4's established posture, it lives in the smallest possible audited kernel. The
slab pool already owns the slab allocation + provenance machinery
(`cons_pool.rs`); the collector extends it. **As built (S2, LANDED)** the unsafe
splits across two audited `#[allow(unsafe_code)]` modules:

- `dreamvm-term::arena_kernel` (gated `dreamvm-term/unsafe-arena`) owns the raw-
  cons primitives that operate on the cons *representation* -- co-located with
  `tagged.rs`'s provenance idiom because the forwarding mark reuses a reserved
  primary tag and the re-tag synthesises a `0b001` word from a fresh to-space
  pointer: `ConsPtr` (`head_word`/`tail_word`/`set_*`, `is_forwarded`/
  `forwarded_to`/`mark_forwarded` -- the `TAG_MOVED` = `0b111` mark in `head` +
  the fwd pointer in `tail` -- and `retag_word` = `expose_provenance() |
  TAG_CONS`), the region-private bump `Slab` (NO free-list / NO cross-thread
  `Arc`; a region is process-local and discarded wholesale), and the
  word<->`Term` boundary (`classify_word`/`slot_word`/`rewrite_slot`/`into_word`/
  `from_word`) so no raw `*mut ConsCell` or int-to-ptr cast leaks above it.
- `dreamvm-gc::collector` (gated `dreamvm-gc/unsafe-arena`, which enables the
  term feature) owns the orchestration over the typed facade: `Region` (a
  `Vec<Slab>` bump arena) + `bulk_reclaim` (drop the slabs wholesale),
  `evacuate(from: ConsPtr, &mut Region) -> ConsPtr`, and the two-cursor
  `cheney_collect(roots, &mut to_space)` scan.

Each `unsafe fn` carries a `# Safety` contract behind a safe facade, exactly as
`cons_pool.rs`'s `alloc_cell` / `free_cell` are. Both crates adopt the
`#![deny(unsafe_code)]` + single `#[allow(unsafe_code)]` module posture ADR 0013
section 4 establishes for `dreamvm-term` (the ADR-0009 amendment note sanctions
it for the gc-arena axis). NB the signature shifted from this section's earlier
sketch (`*mut ConsCell` -> the `ConsPtr` typed wrapper) so the raw pointer never
leaves the audited module and the orchestration layer is safe Rust over the
facade.

### 4.2 Provenance

The non-negotiable rules (ADR 0013 section 4, `tagged.rs` module docs):

- **Never bit-copy a tagged cons `u64` across a relocation.** Copy the 16-byte
  *cell* with `ptr::copy_nonoverlapping`, then synthesize the to-space word
  from `to_ptr.expose_provenance() | TAG_CONS`. The from-space word's
  provenance is from-space's; it must not address a to-space cell.
- **To-space allocation exposes provenance once** (the slab the pool hands the
  to-space region, exposed at slab creation, exactly as `SlabStore::new` does
  today).
- **Recovery is `with_exposed_provenance_mut`** at every deref (cons_ptr's
  existing idiom).
- The forwarding pointer stored in the from-space `tail` word is itself an
  exposed to-space address, recovered the same way.

The slab pool already runs under default permissive-provenance Miri and emits
the known int-to-ptr advisory the N3 kernel emits (`c4-cons-arena.md` section
6, "Miri / provenance posture"); the collector inherits exactly that posture --
no *new* provenance hazard, because every pointer round-trip uses the same
expose/recover pair the pool and `tagged.rs` already use.

### 4.3 The gates (ADR 0009 + ADR 0008)

- **Miri** (`cargo +nightly miri test -p dreamvm-gc` and the cross-crate
  collector integration test): no UAF (the from-space discard must not race a
  live to-space pointer), no double-evacuate (the forwarding mark prevents it),
  no aliasing violation in the two-cursor scan, and -- the load-bearing new
  test -- **a cyclic / shared-substructure list copies each cell exactly once**
  (the forwarding-mark dedup, the property the structural `=:=` model never had
  to get right because it never moved anything). The slab pool's
  `allocating_thread_dies_first_then_freed_elsewhere` regression
  (`cons_pool.rs`) is the template for the cross-thread teardown case under the
  collector.
- **Differential (ADR 0008).** The collector must be **GC-observably identical**
  to the structural model: `=:=` / `==` / `Hash` / `~p` / `~w` / ETF on every
  term before and after a collection must be byte-identical, every committed
  `.beam` fixture must produce identical result terms, and
  `process_info(heap_size / total_heap_size / garbage_collection)` must stay in
  lockstep (the retained `heap_sizes[]` policy guarantees this). The
  GC-reduction-count and the sieve/ring fixtures are the gating workloads. A
  divergence here is a silent BEAM-compat break -- the exact failure class ADR
  0008 exists to catch.
- **The frozen golden oracle** (`tagged.rs`'s `tests/golden_vectors.rs` model):
  capture the pre-collector term projections; the collector must replay them
  byte-equal. Add a **post-GC** golden: build a list, force a collection,
  assert the post-GC term is `=:=` and `~p`-identical to pre-GC.

### 4.4 Why boxed payloads stay non-moving (the hybrid justification)

A pure OTP collector moves *everything* (tuples, the boxed objects, are
`MOVE_BOXED`'d into to-space). DREAM keeps boxed payloads RAII-`Box`-owned and
non-moving because:

- **The measured cost is cons, not boxed.** Sieve/ring/list-heavy workloads
  spend their GC residual on cons spine traversal (ADR 0013's profiles); a
  tuple or map is a single `Box`, not a deep spine, and its `Clone`/`Drop` is
  already O(1) in box count.
- **The slab pool already made cons arena-resident; boxed is still `Box`.**
  Dragging boxed into a moving heap means re-homing every `Boxed` variant's
  owned `Vec`/`Arc` into an arena -- a vastly larger blast radius
  (`Boxed::Tuple(Vec<Term>)`, `HamtMap`, etc. are not fixed-size and do not fit
  a slab) for a smaller win.
- **Boxed liveness can stay structural without correctness risk** in the first
  cut: the cons trace produces the set of *reached* boxed pointers as a
  by-product (every `0b000` word the scan walks through); that set is the boxed
  liveness oracle, replacing the `=:=` HashSet for boxed with a reachability
  set -- but even keeping the structural `=:=` for boxed in cut 1 is sound
  (boxed terms are deep-equal-distinct, so `=:=` liveness over-approximates
  correctly; it is slower, not wrong). Section 8 sequences the boxed-trace
  switch after the cons collector proves out.
- **OTP precedent:** OTP itself keeps ProcBin / off-heap binaries non-moving.
  DREAM's hybrid is the same idea applied one variant wider: cons moves, the
  rest is off-heap-style RAII.

This is a deliberate simplicity call (stewardship/simplicity.md "readability
wins ties; abstraction earns its place"): a hybrid cons-moving / boxed-RAII
collector is dramatically simpler than a full moving heap, attacks the entire
measured residual, and leaves a clean seam to move boxed later if a
boxed-bound workload ever appears (none on the v0.6 horizon).

### 4.5 The feature posture

Per ADR 0009 the collector lands behind `dreamvm-gc/unsafe-arena` (the feature
ADR 0009 section "First applicants" already reserved for "raw-pointer arena
copy phase"). The `safe-cons-box` opt-out in `dreamvm-term` remains the
non-collecting safe path (RAII `Box`, no arena, no unsafe cons). The CI matrix
(ADR 0009 section 7) gains the collector leg: default (pool, RAII-free-list),
`--features unsafe-arena` (collector), `--features safe-cons-box` (safe Box).
The measurement gate (section 9) decides whether the collector becomes default.

---

## 5. The allocation seam: getting `&mut ProcessHeap` to `Term::cons`

The slab pool dodged the "no `&ProcessHeap` in scope at `Term::cons`" problem
with a thread-local pool (`c4-cons-arena.md` section 1.2). The collector
**cannot** dodge it the same way, because allocation must bump the *running
process's* young arena so the collector knows from-space's exact bounds and so a
cell allocated by process A is never in process B's from-space.

But the thread-local seam is *also the answer*, with one addition: a
**thread-local "current process arena" pointer**, set by the scheduler when it
swaps a process onto the slot (the same `current_pid` thread-local the
substrate already uses -- resilience.md "a single `current_pid` ... bakes in a
single-scheduler invariant" -- extended to a `current_arena`). `Term::cons` ->
`cons_pool::alloc_cell` already routes through a thread-local; the collector's
version routes through the thread-local *current arena* instead of an
anonymous per-thread pool. A process runs on one scheduler thread at a time
(`ProcessHeap` is `Send + !Sync`), so the current-arena thread-local is set on
context-in and cleared on context-out, and every `Term::cons` during that
process's slot lands in that process's arena. **No `Term::cons` signature
changes** -- the seam is the thread-local swap, exactly the property the slab
pool relied on, now carrying a process-arena handle instead of a bare pool.

The multi-scheduler bias (resilience.md): the current-arena thread-local is
per-scheduler-thread and set at context-switch, which is the multi-scheduler-
correct shape from the first cut (each scheduler thread has its own current
arena; no global mutable arena state).

One sharp edge: a `Term::cons` called **outside** a process slot (BIF setup,
loader literals, test harness) has no current arena. Those allocations fall back
to the heap-independent `Box`-RAII representation (`safe-cons-box` form) -- the
same form ETS/cross-sched use. A literal cons list compiled into a module is
GC-independent (it is never collected; OTP keeps literals in a separate
non-moving literal area, `erts_garbage_collect_literals`), so the `Box`-RAII
fallback for literals is the correct OTP-faithful behaviour, not a hack.

---

## 6. Interaction with the slab pool: the pool becomes the young-gen substrate

The slab pool is not replaced -- it is **promoted to the collector's allocation
substrate**. Today the pool recycles freed cells via an intrusive free-list
(per-cell free on `Term::Drop`). Under the collector:

- **Allocation** still bump-allocates from a slab (the pool's `alloc` bump
  path, `cons_pool.rs:309`) -- the to-space alloc cursor *is* a pool bump
  cursor over the to-space region's slabs.
- **The free-list and per-cell `free_cell` go away for arena cells.** Cons
  cells are no longer freed individually; they are reclaimed by **bulk
  from-space discard** -- the whole from-space region's slabs are returned to
  the pool's slab free pool in one operation. This is strictly *less*
  bookkeeping than the free-list (no per-cell free, no intrusive `FreeLink`,
  no live-count-on-free), so the hot path gets *faster*, not slower.
- **The `Arc`-owned, live-cell-counted slab lifetime** (`c4-cons-arena.md`
  section 9) is **retained and simplified**: a region's slabs are co-owned by
  the process's `ProcessHeap` (the arena) and freed when the region is
  discarded. The cross-thread teardown hazard the pool solved still applies
  (a process's arena torn down on a different thread than allocated it -- e.g.
  the `dets_probe` `ProcessTable` teardown), and the `Arc`-owned slab model is
  exactly the fix; the collector inherits it unchanged. The difference: the
  collector discards regions at GC time *and* at process death, vs. the pool's
  per-cell free.

So the relationship is: **pool = how slabs are allocated and recycled;
collector = when and how cells within slabs are reclaimed.** The pool's
malloc-elimination win (2.21x) is *kept* -- the collector still gets cells from
slabs, not `malloc` -- and the collector *adds* the GC-spine win on top by
making dead-cell reclamation O(1)-bulk instead of O(spine) structural.

---

## 7. The differential and the behavioural-identity bar (ADR 0008)

The collector changes the GC's *correctness model* (reachability trace vs.
structural `=:=`), so it is an ADR-0008-differential-gated change. The bar:

- **Term semantics byte-identical across a collection.** For every term shape
  (proper/improper lists, nested lists, shared substructure, cyclic-via-pdict
  references, lists-in-tuples-in-maps), `=:=` / `==` / `compare/2` ordering /
  `Hash` / `~p` / `~w` / ETF encode must be identical before and after a forced
  GC. The forwarding-mark dedup is the property that makes shared substructure
  survive correctly -- a list `[X | X]` where both cells reach the same tail
  must copy that tail **once**, or the post-GC term diverges (two distinct
  copies where there was one shared tail; observable via `term_to_binary`
  sharing in OTP's `t2b` with the sharing flag, and via identity in tracing).
- **Rootset completeness is differential-gated.** A term reachable only from
  the mailbox, pdict, seq_trace_token, or the exit-reason field must survive a
  GC. The test: stash a uniquely-shaped term in each root location, force a
  GC with empty registers, assert the term is intact. (This is the gap section
  2.1 flags -- structural `=:=` masked incomplete rootsets; the trace makes
  incompleteness a UAF, so each root location gets an explicit survival test.)
- **`process_info` lockstep.** `heap_size`, `total_heap_size`,
  `garbage_collection` (`minor_gcs`, `fullsweep_after`) must match C BEAM. The
  retained `heap_sizes[]` policy and `minor_gc_count` bookkeeping
  (`heap.rs`) guarantee this; the collector must not perturb the *sizes*, only
  the *mechanism*.
- **Reduction accounting.** GC costs reductions in OTP; the collector's
  reduction charge must track the trace cost (live cells copied) the way OTP
  charges by words moved, so a GC-heavy workload's reduction count stays
  comparable (the differential oracle's reduction-count fixtures).

The discipline (CLAUDE.md): do not work around a failing oracle by changing the
oracle. A post-GC divergence is a collector bug.

---

## 8. Sequencing: incremental, not atomic-everywhere

The cons-ownership flip (section 1.4) is atomic *for the cons variant*, but the
surrounding work stages so the flip touches the smallest surface and every
intermediate state is green and shippable.

- **S0 -- Rootset completion (SAFE, lands first, independently valuable).**
  Extend `run_loop/mod.rs:1061` root gathering to the full OTP rootset
  (pdict, mailbox, seq_trace_token, fvalue, ftrace, group_leader, parent). This
  is correct *under the current structural model too* (it just adds roots that
  happen to already survive via `=:=` coincidence), so it lands green against
  the existing GC with no behavioural change, and it is the prerequisite the
  trace needs. *Oracle: each-root-location survival fixtures (section 7) pass
  on the current GC.* Individually revertable.

- **S1 -- The copy-into-arena seam (SAFE, on top of RAII). DONE.**
  `Term::copy_into(&mut Arena)` and the `current_arena` thread-local landed in
  `dreamvm-term` (`src/arena.rs`): `Arena` is a zero-sized destination handle
  (`Arena::current()`) in the RAII era, `copy_into` enters a `current_arena`
  scope then performs the RAII `clone` -- behaviourally `clone`, green by
  construction. The three cross-boundary copy sites are routed through it:
  message send (`Process::push_with_token` -- the OTP `copy_struct` point every
  send path funnels through), ETS (`Table::insert_one` table-owned copy +
  `Table::lookup` reader-arena copy-out), and the cross-scheduler transient
  (`route_send`'s `CrossSchedSignal::Send` message). The S3 flip is now a
  change to `copy_into`'s body alone + `cons_alloc` consulting `current_arena`,
  not a hunt across the codebase. *Oracle: green by construction
  (copy_into == clone under RAII) -- the differential, ETS, and
  message-passing suites pass unchanged.*

- **S2 -- The Region + Cheney kernel (UNSAFE, behind `unsafe-arena`, NOT yet
  wired). DONE.** The isolated Cheney copying kernel landed behind the
  `unsafe-arena` feature (default OFF), split across two audited
  `#[allow(unsafe_code)]` modules:
  - `dreamvm-term::arena_kernel` (the third audited module in the crate, after
    `tagged` + `cons_pool`) owns the raw-cons primitives -- `ConsPtr` (head/tail
    read/write, the `TAG_MOVED` = `0b111` forwarding-mark read/write, the
    re-tag-into-a-cons-word op), the region-private bump `Slab`, and the
    word<->`Term` boundary (`classify_word`, `slot_word`, `rewrite_slot`,
    `into_word`, `from_word`). It co-locates the provenance discipline with the
    cons representation it operates on (`tagged.rs`'s expose/recover idiom), so
    no raw `*mut ConsCell` or int-to-ptr cast leaks above it.
  - `dreamvm-gc::collector` (the single audited module in `dreamvm-gc`; the crate
    relaxes `forbid`->`deny` + the one allow-module under the feature) owns the
    orchestration -- `Region` (a `Vec<Slab>` bump arena), `evacuate(from,
    &mut Region) -> ConsPtr` (forwarding-check-then-copy-then-mark), the
    two-cursor `cheney_collect(roots, &mut to_space)` scan (evacuate roots,
    rewrite slots in place, then scan to-space copying the transitive cons
    closure), and `Region::bulk_reclaim` (drop from-space's slabs wholesale).

  Boxed payloads are NOT moved (section 4.4): a non-cons word is passed through
  unchanged. The forwarding mark dedups shared/cyclic substructure to copy-once.
  Not yet called by the live GC. *Oracle: Miri (`cargo +nightly miri test -p
  dreamvm-gc --features unsafe-arena collector`) GREEN + the copy-once / improper
  / deep-spine (50k, iterative, no overflow) / multi-slab / dead-cells / cyclic
  property tests. `just gate` + `cargo test --workspace` green with the feature
  OFF (the live VM is unchanged -- behaviour-identical).*

- **S3 -- The flip (UNSAFE, the atomic cons-ownership inversion).** In one
  commit: cons `Drop` -> no-op, cons `Clone` -> word copy, `Term::cons` ->
  current-arena alloc (with the `Box`-RAII fallback for no-arena contexts),
  `ProcessHeap::gc_minor`/`gc_major` -> the Cheney scan over the cons regions
  (boxed liveness stays structural `=:=` this cut, section 4.4). This is the
  irreducible flag-day for the cons variant; S0-S2 shrank it to "swap the three
  cons primitives + the GC entry points." *Oracle: the full ADR-0008
  differential pass -- the gating bar for the whole collector.*

#### S3 attempt 1: BLOCKED on an unbuilt precondition (the scheduler arena seam)

A focused S3 implementation pass (2026-06-13) found that the "swap three cons
primitives + the GC entry points" framing above **understates S3 by an entire
prerequisite chunk**, and that throwing the flip in its current scope produces an
unsound VM that fails every S3 gate. The flip was NOT landed; the collector stays
gated (default OFF, S2-isolated). The findings, so the next attempt sequences the
missing pieces first (finding 1 -- the scheduler arena seam -- is now BUILT as
S3a; findings 2 + 3 remain S3b's coupled work):

1. **The `current_arena` seam is never set on context-in.** Section 5's whole
   model rests on the scheduler setting a per-process `current_arena` (a live
   `*mut Region` / `*mut ProcessHeap`) when it swaps a process onto a slot, so
   that every `Term::cons` during that slot bumps the running process's young
   arena. As built, the S1 `current_arena` thread-local
   (`dreamvm-term/src/arena.rs`) is a **presence marker set ONLY inside a
   `copy_into` scope** (the 3 cross-boundary sites: message send, ETS insert,
   ETS lookup). There is **no `enter_arena` / context-switch hook in
   `dreamvm-sched`** -- grep confirms `CURRENT_ARENA` is touched only by
   `CurrentArena::enter` from `copy_into`. So during normal interpreter
   execution (the entire sieve/ring hot path), `Term::cons` has **no arena**, and
   the design's no-arena fallback (`Box`-RAII) would catch every hot-path cons
   allocation. Consequence: with cons `Drop` made a global no-op, those
   pool/`Box` cons cells are owned by no `Region`, so the Cheney scan never
   reclaims them (it scans `Region`s) AND RAII no longer frees them -> an
   unbounded leak of exactly the hot-path cells the collector exists to manage.
   The perf win evaporates while correctness breaks. **This seam (the scheduler
   setting a real per-process arena on context-in, and `ProcessHeap` owning that
   `Region`) is a prerequisite chunk that must land BEFORE the flip; it lives in
   `dreamvm-sched` + `dreamvm-gc`, NOT in the two-crate `dreamvm-term` +
   `dreamvm-gc` flip surface.**

2. **A global cons-`Drop`-no-op breaks boxed-payload reclamation.** Cons `Drop`
   (`tagged::drop_word`) is the ONLY path that reaches a list's boxed heads to
   drop them: it walks the spine and `drop(head)`s each element. Today a register
   overwrite (`process.x_regs[i] = arg.clone()`, millions/sec) drops the old
   `Term`, and for a list of boxed terms (`[<<bin>>, make_ref(), Resource]`) the
   spine walk fires each boxed head's `Drop` -- Arc decrements, and the
   `ForceCloseResourceDropHook` close (socket/fd/NIF-resource destructor) when it
   is the last holder. Make cons `Drop` a no-op and **nothing reaches those boxed
   heads at the point the list dies**: the cons cell no-ops, and the boxed head's
   `Drop` is never run. Boxed liveness "stays structural this cut" (section 4.4,
   step 2.2.7) presumes the GC's boxed pass fires the hook for dead boxed terms
   -- but the *current* boxed liveness lives in the `young: Vec<Term>`
   **snapshot-filter** `gc_minor` (it filters CLONES of roots by `=:=`), a model
   that is incompatible with cons `Clone`-as-word-copy (the snapshot push
   `proc_heap.alloc(slot.clone())` would share cells with live roots rather than
   own independent copies). Reconciling boxed-RAII reclamation with no-op-cons-
   `Drop` requires the boxed-liveness-via-the-trace work (**S4**) and a boxed
   ownership model the GC sweeps -- it is NOT a "this cut, structural" freebie on
   top of the existing snapshot filter.

3. **`ProcessHeap` is a snapshot filter, not an arena heap.** The design (section
   1.3) assumes `ProcessHeap` already "is the per-process arena owner" and S3 just
   routes `gc_minor`/`gc_major` "through the Cheney scan over the cons regions."
   In reality `ProcessHeap.young`/`old` are `Vec<Term>` holding **deep clones of
   root terms** (`run_loop/mod.rs` pushes `slot.clone()` per root, then `gc_minor`
   keeps the ones `=:=` a root). The canonical terms (and their cons cells) live
   in `x_regs`/`y_stack`/`pdict`/`mailbox` and are RAII-pool-owned. Turning
   `ProcessHeap` into a real from-space/to-space `Region` owner is a ground-up
   rewrite of the heap model, not a routing change -- and it is the same
   prerequisite as (1).

**Corrected sequencing (the flip is NOT a single two-crate commit):**

- **S3a -- Scheduler arena seam (SAFE, INERT, `dreamvm-sched` + `dreamvm-gc` +
  `dreamvm-term`). DONE.** `ProcessHeap` gained a real per-process young
  `Region` field (behind `unsafe-arena`, `heap.rs`) and a `young_region_ptr` /
  `install_arena` pair; `dreamvm_gc::exit_arena` is the paired clear. The
  `dreamvm-term` `current_arena` thread-local (`arena.rs`) was widened from the
  S1 presence bool to a type-erased `Cell<*mut ()>` with public
  `set_current_arena` / `clear_current_arena` / `current_arena_ptr` (layer 4
  cannot name the layer-6 `Region`, so the pointer is opaque; the `copy_into`
  scope guard now saves/restores the pointer with a non-null sentinel so a
  `copy_into` nested in a slot composes). The scheduler run loop
  (`run_loop/mod.rs`) calls `proc.heap.install_arena()` on context-IN (before
  `ProcessBifCtx` takes the `&mut self.table` borrow) and `dreamvm_gc::exit_arena()`
  on context-OUT (after the dispatch block releases it), bracketing the slot
  exactly as `set_current_pid` / `clear_current_pid` do. **INERT with the flip
  OFF**: `cons_alloc` does not consult `current_arena`, so the live VM allocates
  cons via the RAII slab pool unchanged and the `Region` stays empty (an explicit
  `installed_arena_is_inert_with_flip_off` test asserts this); with `unsafe-arena`
  OFF in the default build, `install_arena`/`exit_arena` are no-ops and the heap
  carries no extra field, so the default build is byte-identical. This is the
  precondition the design's section 5 presupposes and that the S3-attempt-1
  analysis found was never built; it crosses the three-crate boundary, which is
  why S3 was never a `dreamvm-term`+`dreamvm-gc`-only commit. *Oracle: the
  arena round-trip + per-process + inert seam tests (Miri-green under the
  feature) + the full `cargo test --workspace` differential suite unchanged
  (behaviour-identical).*
- **S3a' -- The slot-stable-arena prerequisite (SAFE, INERT, `dreamvm-gc` +
  `dreamvm-process`). DONE (section 8.1 option B).** `ProcessHeap.young_region`
  became `Box<Region>` (heap-indirect the *arena only*, not the `Process`), so
  the boxed `Region`'s heap allocation is move-stable: a `ProcessTable` rehash or
  a migration-via-inbox `Process` move memcpies the `Box`'s 8-byte pointer and
  leaves the `Region` where it was. `young_region_ptr` now returns
  `&raw mut *self.young_region` (the heap address), and a new
  `dreamvm_gc::region_is_empty_via_ptr` is the typed deref side
  (`dreamvm-term` cannot name `Region`; the gc crate re-derives it). The
  load-bearing test (`dreamvm-process::boxed_young_region_survives_table_rehash`,
  behind a `dreamvm-process/unsafe-arena` passthrough) pins a process's arena
  pointer, spawns enough siblings to cross the `HashMap` load factor (forcing the
  exact mid-slot `processes.insert` rehash the blocker named), and asserts the
  pointer is unchanged + still derefs to the live empty region; reverting to an
  inline `Region` fails it (the address moves), proving the `Box` is what makes
  the pointer slot-stable. **INERT with the flip OFF**: `cons_alloc` still does
  not consult `current_arena`; with `unsafe-arena` OFF the heap carries no extra
  field, so the default build is byte-identical. This is the ADR-0014-preserving
  fix (the PCB is still stored by value; one field gains a heap box). *Oracle:
  the rehash-survival test (+ its inline negative control) + the full
  `cargo test --workspace` differential suite unchanged.*

- **S3b -- The cons flip + the boxed-trace reclamation TOGETHER (UNSAFE).
  DEFERRED -- now an indivisible heap-model rewrite, not a primitive swap (the
  section-8.1 blocker is cleared by S3a', but the remaining scope is large; see
  the "Remaining scope" addendum).** The intended scope: on top of S3a', cons
  `Drop` no-op / `Clone` word-copy / `cons` arena-alloc (teach `cons_alloc` to
  consult the now-slot-stable `current_arena`) / `copy_into` evacuate,
  `gc_minor`/`gc_major` Cheney scan over the per-process `Region` (S3a's field),
  AND the boxed-payload reclamation the no-op `Drop` strands (the
  section-2.2.7 boxed pass that fires `ResourceDropHook` for dead boxed heads --
  which the current snapshot filter cannot host). This couples what the roadmap
  split as S3+S4, because the no-op cons `Drop` makes the boxed pass a
  *correctness* requirement, not a perf follow-on -- so the flip cannot land
  partially and pass its gate.

S2 + S3a + S3a' are the banked, green, isolated outcome. S3b is deferred on the
"Remaining scope" addendum to section 8.1.

- **S4 -- Boxed liveness via the trace (perf, optional).** Replace the boxed
  `=:=` HashSet with the reach-set the cons trace already produces. Pure perf;
  behaviourally identical. *Oracle: differential + criterion.*

- **S5 -- Cross-sched / ETS representation hardening.** Confirm the transient
  `Box`-RAII (intra-node) and ETF (inter-node) cross-boundary forms under load
  (pg-mesh, the acceptance cluster). *Oracle: `just acceptance`.*

#### Section 8.1: S3b attempt -- BLOCKED on the slot-stable-arena precondition (the by-value `ProcessTable` invalidates the installed `Region` pointer)

A focused S3b implementation pass (2026-06-13) verified the sharp edge S3a left
open before touching the flip, found it is a **real hazard rooted in an ADR-0014
invariant**, and -- per the project's "do not force an unsound flip; a correct
'blocked, here is why' beats a botched flip" discipline -- did NOT land the flip.
The collector stays gated (default OFF, S2 + S3a isolated; the default build is
byte-identical). This section records the blocker precisely so the next attempt
sequences the missing piece first.

**The precondition the design assumed (section 5).** `cons_alloc`, once the flip
wires it to consult `current_arena`, derefs a `*mut Region` for *every* cons
allocation in the running process's slot. S3a installs that pointer at
context-IN as `&raw mut self.young_region` -- the address of a field embedded
*inline* inside the running process's `ProcessHeap`, inside its `Process`, inside
the scheduler's `ProcessTable`. For the deref to be sound the `Process` (and thus
that embedded field) **must not move in memory between context-IN and
context-OUT**. S3a's own note hedged this as "confirm no slot-time table
reallocation moves a live `Process`." It does.

**The hazard, with the load-bearing facts.**

1. **`Process` lives by value, inline, in a growable `HashMap`.**
   `ProcessTable.processes` is `HashMap<ErlPid, Process>`
   (`dreamvm-process/src/table.rs`), constructed with `HashMap::new()` (capacity
   0, never pre-sized to `max_processes`). `young_region` is a directly-embedded
   field of `ProcessHeap` (`dreamvm-gc/src/heap.rs`), which is a directly-embedded
   field of `Process` (`dreamvm-process/src/process.rs`). No `Box`/`Arc`
   indirection: a `Process`'s address is the address of a slot in the `HashMap`'s
   bucket array.

2. **`spawn`/`spawn_link`/`spawn_monitor` insert into that `HashMap`
   *synchronously, mid-slot*.** The spawn BIFs
   (`dreamvm-bif-erlang/src/process.rs`) call `table.try_spawn_from` /
   `table.try_spawn_link` on the live `&mut self.table` reached through
   `ProcessBifCtx` *inside the dispatch block*; those call `spawn_impl`, which
   does `self.processes.insert(erl_pid, process)` (`table.rs`) right then. They
   are NOT deferred -- `spawn_requests`/`drain_spawn_intents` handle a different
   path and run *after* context-OUT.

3. **A mid-slot `HashMap::insert` that crosses the load-factor threshold rehashes
   and relocates every entry**, including the running process. The instant that
   happens, the `*mut Region` installed at context-IN dangles. The very next
   `Term::cons` in the slot (and the hot path allocates cons cells constantly)
   would bump-allocate through a freed/moved `Region` -- a textbook
   use-after-free / use-after-move. This is not a corner case: a list-building
   process that spawns a worker is the common shape, and the table starts at
   capacity 0 so early spawns rehash routinely.

A naive S3b flip therefore fails its own Miri gate by construction (UAF in the
live-flip path), and the design's section-5 "the thread-local carries a slot-stable
`*mut Region`" model is simply not true on this runtime. The S2-attempt-1 author
refused to ship on weaker evidence than this; the same call holds here.

**Why the obvious fix is itself blocked.** The investigation's first instinct --
store `Process` behind a `Box` (`HashMap<ErlPid, Box<Process>>`) so its address is
stable across a rehash -- **violates ADR 0014**, which makes by-value `Process`
storage a *central, explicitly-defended* invariant: the lock-free per-instruction
`get_mut`, the move-via-inbox migration model, and every R1-R6 seam rest on it,
and the ADR specifically *rejects* the indirection alternative
(`DashMap<Pid, Mutex<Process>>` and, by the same reasoning, any heap-indirected
PCB). So "box the Process" is not a free safe fix -- it is an ADR-level reversal
that needs its own decision with its own trigger. This is a genuine, unreconciled
design conflict between two banked decisions: ADR 0014's by-value table and this
doc's section-5 slot-stable-arena assumption. It was never surfaced because S0-S3a
are all inert with the flip OFF.

**Re-sequencing -- the prerequisite chunk S3b needs (call it S3a').** Before the
flip can land, the running process's young `Region` must live somewhere with a
**slot-stable address that no mid-slot table mutation can move.** Candidate seams,
in rough order of preference (each needs its own validation pass; none is
free-standing-shippable as part of *this* chunk because each is a non-trivial
ownership change and the flip cannot land until one is chosen and proven):

- **(A) Move the young `Region` off the table-resident `Process` and onto the
  scheduler-local slot the dispatch loop already drives by stable `&mut`.** The
  interpreter state for the running process lives in the `Pool`'s `Task`
  (`task.interp`, driven by `Dispatcher::new(&mut task.interp, ...)`), *not* in
  the table-resident `Process`. The `Task` is held by `&mut` for the whole slot
  and is not inserted-into mid-slot the way the table is. Hanging the active
  young `Region` (or a `Box<Region>` / pinned handle) off the slot's `Task`, or
  off a scheduler-thread-local owned by the run loop rather than by a `HashMap`
  slot, gives `cons_alloc` a pointer the slot owns and nothing relocates. This
  keeps ADR 0014's by-value `Process` intact (the `Region`'s *storage* moves to
  the scheduler, the `Process` PCB does not gain indirection). Cost: the
  context-switch must move the `Region` between the table-resident `Process` and
  the slot-active home on context-IN/OUT (or the `Region` lives permanently on
  the `Task` and the `ProcessHeap` snapshot bookkeeping references it), and the
  GC entry points read it from the new home. This is the most ADR-faithful path
  and is the recommended next chunk.

- **(B) `Box<Region>` on the `ProcessHeap`** (heap-indirect the *arena only*, not
  the whole `Process`). `young_region: Box<Region>` makes the `Region` itself
  address-stable across a `Process` move (the `Box`'s heap allocation does not
  move when the `HashMap` rehashes the `Process` that owns the `Box`); the
  installed pointer would be `&raw mut *self.young_region`. This is a much smaller
  blast radius than boxing the whole `Process` and does **not** touch ADR 0014's
  by-value-`Process` rule (the PCB is still stored by value; only one of its
  fields gains a heap box). It costs one pointer-chase + one allocation per
  process. Needs a check that nothing else takes the address of `Region`'s
  *contents* expecting them inline. This is the cheapest correct fix and may be
  preferable to (A) if the per-process `Box` allocation is acceptable.

- **(C) Pin the table** (pre-size `HashMap::with_capacity(max_processes)` so no
  rehash ever occurs, or swap to a stable-address container). **Rejected:** a
  table sized to `+P` (default ~262k) wastes memory for the common small-process
  case, and "no rehash ever" is a fragile invariant one `insert` past the
  reserve silently breaks -- exactly the kind of action-at-a-distance UB the
  unsafe gate exists to forbid. A stable-address container (slab/`elsa`/`Box`
  arena) is really option (A)/(B) wearing a different hat.

The chosen seam is an ADR-touching call (it sits at the ADR-0014 / section-5
boundary), so the next attempt opens with that decision -- most likely **(B)
`Box<Region>` as the minimal ADR-0014-preserving fix, or (A) if the
context-switch `Region` hand-off proves cleaner** -- lands it as a SAFE +
INERT chunk (the `Box` indirection is behaviour-identical with the flip OFF, the
same posture S3a shipped), and only then re-attempts the flip on a now-genuinely-
slot-stable arena.

**Boxed-payload reclamation (finding 2 from S3-attempt-1) is unaffected by this
blocker but remains coupled to the flip.** It is still a correctness requirement
the moment cons `Drop` becomes a no-op; it does not become shippable on its own
ahead of the flip (a boxed-reclaim pass with cons `Drop` still freeing would be
dead code). It rides with S3b once the arena seam is stable.

**What the BLOCKED attempt banked:** the verification itself (the slot-stable-arena
precondition was false, with the exact mechanism and the ADR-0014 conflict named),
this section, and the re-sequenced plan. The criterion delta was **not measured**
that attempt: there was no flip to measure, and benching the unbuilt arena path
would be fabrication.

#### Section 8.1 (continued): option B landed (S3a') -- the blocker is CLEARED

A follow-on pass (2026-06-13) landed **option B**: `young_region: Box<Region>`
on `ProcessHeap`, `young_region_ptr` returning the heap `Region`'s address
(`&raw mut *self.young_region`), and `dreamvm_gc::region_is_empty_via_ptr` as the
typed deref side. The decisive verification is the rehash-survival test
(`dreamvm-process::boxed_young_region_survives_table_rehash`): it forces the exact
mid-slot `HashMap` rehash the blocker named and asserts the installed pointer is
unchanged. As a negative control, reverting the field to an inline `Region` makes
the same test fail (`left != right`, the address moving from one bucket-array slot
to another) -- so the `Box` is genuinely what makes the pointer slot-stable, not
incidental. Migration-via-inbox (ADR 0014) is covered by the same reasoning: the
pointer is live only *within* a slot (installed at context-IN, cleared at
context-OUT), migration is a by-value `Process` move at a *slot boundary*, and a
`Box`'s pointee is move-stable regardless. The change is SAFE + INERT with the
flip OFF (the default build is byte-identical) and preserves ADR 0014 (the PCB is
still stored by value; only one of its fields gains a heap box -- the lock-free
per-instruction `get_mut` still hands back `&mut Process` from the inline slot).

#### Remaining scope -- why S3b is DEFERRED even with the blocker cleared

S3a' removes the *correctness contradiction* (the dangling pointer). It does not
shrink S3b to "swap three primitives." Two facts make the flip an indivisible
heap-model rewrite that cannot land green incrementally:

1. **A fresh layering seam: `cons_alloc` cannot name `Region`.** The flip's
   "`cons_alloc` consults `current_arena` and bumps the per-process `Region`"
   step assumes `cons_alloc` (in `dreamvm-term::tagged`, **layer 4**) can bump a
   `Region` (in `dreamvm-gc::collector`, **layer 6**). It cannot -- `dreamvm-term`
   does not (and per the layer DAG must not) depend on `dreamvm-gc`. The
   `current_arena` thread-local is a type-erased `*mut ()` precisely because of
   this; the *deref-and-bump* must happen through a seam `dreamvm-term` owns. The
   tractable resolution is to **move `Region` (and its `bump`/`cell_at`/
   `bulk_reclaim`) down into `dreamvm-term::arena_kernel`** -- `Region` is only a
   `Vec<Slab>` and `Slab`/`ConsPtr` already live there, so the type has no
   layer-6 dependency; the Cheney scan (`evacuate`/`cheney_collect`) stays in
   `dreamvm-gc` operating on the relocated `Region`. That move is itself a
   non-trivial refactor of the S2 kernel + the collector tests + the heap field
   type, and it is only the *first* of four coupled components.

2. **Findings 2 + 3 make the flip atomic and large.** The moment cons `Drop`
   becomes a global no-op (finding 2), every list death across the whole VM stops
   reaching boxed heads, so the GC's boxed-reclamation pass must be *fully built
   and wired* in the same flip or the VM leaks `ResourceDropHook` closes + Arc
   decrements everywhere. And `ProcessHeap`'s `gc_minor`/`gc_major` are today a
   snapshot-`Vec<Term>`-`=:=`-filter, not a from-space/to-space `Region` owner
   (finding 3) -- routing them through the Cheney scan is a ground-up heap-model
   rewrite, not a call-site change. The full ADR-0008 differential gate cannot be
   partially satisfied: a half-flip is an unsound VM. Per the project discipline
   ("a correct 'still deferred, here is the precise reason' beats a botched
   flip"), the flip is left for a dedicated chunk that lands all four components
   (the `Region` layer move, the cons primitive swap, the heap-model rewrite, the
   boxed-reclamation pass) atomically against the differential + Miri + the
   ADR-0009 >=20% sieve/ring criterion.

The criterion delta is **still not measured**: there is no flip to bench, and
benching the unbuilt arena bump path would be fabrication. The >=20% ADR-0009
gate is owed by the chunk that lands the flip; S3a' is a pure plumbing/stability
change with no allocation-path effect to measure (the `Box` is inert until the
flip; the default build is byte-identical, so there is nothing to compare).

### Rollback story

S3 is the only non-trivially-revertable step. Its rollback is a single revert
that restores cons `Drop`/`Clone`/`cons` to the pool path and `gc_minor`/
`gc_major` to the structural filter -- the pool path is *retained* as the
`safe-cons-box`-adjacent non-collecting default, so reverting S3 lands back on
the shipped, green, 2.21x slab-pool VM with zero residual risk. S0/S1/S2 are
independently green and need no revert. The collector defaults OFF
(`unsafe-arena` opt-in) until its differential + Miri + measurement gates are
all green and CI runs all three matrix legs (ADR 0009 section 7), at which
point the default-flip is a separate, reversible decision (the same discipline
the slab pool's default-flip followed).

---

## 9. The benchmark target and expected delta

The named v0.6 perf-bar workloads the GC-spine residual dominates:

- **sieve N=2000.** Post-slab-pool: ~510x vs C BEAM (down from ~1043x). The
  residual is GC spine traversal: structural `=:=` liveness (O(spine) per term)
  + deep-clone root snapshotting + per-cell free. The Cheney collector makes
  liveness O(live cons) with O(1) per-cell work, eliminates the deep-clone
  snapshot (roots are `&mut` slots, not value copies), and eliminates per-cell
  free (bulk from-space discard). **Expected: sieve into the low-hundreds-x or
  below** -- the structural model's per-term spine walk is the dominant
  remaining sieve cost, and removing it is the largest single GC move left. A
  conservative target is **>=2x on sieve over the slab-pool baseline** (the
  ADR-0009 gate is >=20%; the GC-spine residual is far larger than 20% of
  sieve's current time, so clearing the gate is expected with headroom). The
  honest unknown: how much of sieve's ~510x is GC-spine vs. dispatch -- S2's
  isolated benchmark + S3's measured delta resolve it before the flip ships,
  the ADR-0013-section-4 "enter the unsafe with measured evidence" discipline.
- **ring.** ~85x. Ring is message-passing-bound; the copying send (section 3.1)
  copies each message's (small) cons content into the receiver arena. Expected:
  modest GC improvement (less per-message GC pressure as dead message cells
  bulk-reclaim), but ring's residual is more dispatch/scheduling than GC-spine,
  so a smaller delta than sieve -- bench it, do not assume.
- **factorial (0.68x, DREAM wins).** Bignum-bound, no cons spine. Must **not
  regress** -- the collector touches only cons; factorial's bignums are boxed
  and non-moving. Guard with the existing factorial fixture + criterion (the
  ADR-0013 N4 bignum-guard discipline applies).

The measurement is captured the slab-pool way (`c4-cons-arena.md` sections 4,
6): `scripts/perf-throughput.sh` (or focused sieve/ring timing), release build,
same host, baseline (slab pool) vs. collector, 15 interleaved reps median wall,
output `diff`-clean between paths. The evidence is banked in the commit body and
this section before any default-flip.

---

## 10. Open questions resolved here, deferred elsewhere

- **Move boxed payloads too?** Deferred (section 4.4). No boxed-bound workload
  on the v0.6 horizon; the hybrid attacks the whole measured residual; a clean
  seam (the reach-set) is left for a future boxed-moving chunk with its own ADR
  if a forcing function appears.
- **Generational vs. single-space for cons?** Generational, retained
  (section 2.2). The OTP `heap_sizes[]` policy and `process_info` observability
  depend on the young/old split; the Cheney scan respects it (minor copies
  young-from-space to old; major collects both).
- **One global GC ADR or fold into 0009/0013?** This doc is the design; the
  load-bearing ADR change is an **amendment to ADR 0009** (the `unsafe-arena`
  applicant graduates from "candidate" to "specified, gated, measurement-
  pending") and a **note in ADR 0013** (its named C4 follow-on's collection
  half is specified here). The GC's correctness-model change is ADR-0008-
  governed (the differential bar, section 7). No new top-level ADR is needed --
  the decisions compose from 0008/0009/0013, which is the simpler shape.
