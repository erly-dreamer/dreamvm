# C4 cons-cell arena implementation playbook (the sieve lever)

Status: Closed. Historical implementation playbook. The owning cons slab and arena
collector described below are retired. The ordinary runtime uses the B5
RegionSet and selected ProcessHeap collector; see
[dreamvm-core-word](../../crates/dreamvm-core-word.md) and
[dreamvm-core-heap](../../crates/dreamvm-core-heap.md). The following status and measurements
record the original implementation, not current feature defaults.

Historical status: LANDED + DEFAULT ON. The slab pool is the default cons path; the safe
`Box` path is behind an opt-out `safe-cons-box` feature. The cross-thread
teardown UAF that blocked the first default-on attempt (section 9) is RESOLVED:
slab storage is now `Arc`-owned and live-cell-counted, so a slab outlives its
allocating thread until its last live cell is freed. The copying-collector
follow-on that section 7 originally framed as DEFERRED has since SHIPPED behind
`dreamvm-gc/unsafe-arena`, enabled by default in the `dreamvm` facade and CLI;
section 7's tail paragraph records the resolution.
Date: 2026-06-13
Governs: ADR 0013's named C4 follow-on, the ADR-0009 perf gate. The pool is now
the DEFAULT cons path; the `dreamvm-term/safe-cons-box` opt-out reverts to `Box`.
(Sections 1-8 below describe the FIRST SLICE as built, which used a default-off
`unsafe-cons-arena` opt-in feature; section 9 records the soundness fix and the
default-on flip that renamed the gate to the `safe-cons-box` opt-out.)
Historical audience: the implementor of the retired C4 path. This playbook
does not govern current allocation changes; use the C1 term contract and
[operation-cost design](../runtime-operation-costs.md).

C4 is the single highest-leverage remaining perf lever per
`docs/perf/status.md`: sieve is the worst-FAIL
workload (~1043x vs C BEAM) and its residual is exactly cons-cell
allocation churn + GC spine work. N3 step 4 (ADR 0013) did the
*enabling* half: cons is now a `0b001`-tagged pointer in
`tagged.rs`. C4 is the *allocation-strategy* half.

---

## 0. The one fact that reshapes the playbook (read this first)

The brief's framing ("replace per-cons `Box::new` with a young-gen
ARENA where the tagged cons pointer points INTO the arena and a copying
collection compacts live cons cells (OTP's young-heap model)") assumes
DREAM's `ProcessHeap` *owns* cons memory the way OTP's heap does. **It
does not.** The investigation that opened this chunk established the
load-bearing fact:

> DREAM's cons cells are **RAII-owned by `Term` values**, not by the GC.
> A `ConsCell` is freed when its owning `Term` is dropped, via
> `Term::Drop -> tagged::drop_word -> cons_take -> Box::from_raw`. The
> `ProcessHeap` in `dreamvm-gc` is a **`Vec<Term>` structural-equality
> bookkeeping structure** that snapshots the live register file at slot
> boundaries and promotes/drops *whole `Term` values*; it never touches
> an individual `ConsCell` allocation, and the tagged cons pointer does
> NOT point into any `ProcessHeap`-owned region.

Evidence (all in this tree):

- `crates/dreamvm-term/src/tagged.rs`: `cons_alloc` (`Box::new`) and
  `cons_take` (`Box::from_raw`) are the ONLY cons alloc/free sites.
- `crates/dreamvm-term/src/term.rs`: `Term::cons` (the only public
  cons constructor), `Term::Drop`, `Term::Clone` all route through
  `tagged.rs`; `Term` owns its cons subtree.
- `crates/dreamvm-gc/src/heap.rs`: `ProcessHeap::{alloc,gc_minor,
  gc_major}` push/drain `Vec<Term>` and test liveness with a
  `HashSet<&Term>` over roots (structural `=:=`), then drop dead
  `Term`s (whose own `Drop` frees their cons cells). The header comment
  already says so: "there is therefore no pointer-forwarding phase."

### What this means for the design

A *true* OTP copying arena GC (the arena owns memory, the collector
bulk-frees dead regions, the tagged pointer is into the arena) is
**incompatible with the current RAII ownership model** without ripping
out `Term::Drop`/`Clone`, the message-passing deep-copy path, the ETF
encode/decode ownership, and the `ProcessHeap` liveness model all at
once. That is a multi-chunk, whole-VM ownership flip (it is the *real*
"copying GC" milestone, sequenced as a follow-on, section 7), not a
single landable chunk, and shipping a half-working unsafe collector that
double-frees on the message path is exactly the failure mode the brief
forbids ("Do NOT ship a half-working unsafe collector").

So C4's *first slice* attacks the measured sieve cost (**the per-cons
`malloc`/`free` round-trip**) while preserving the RAII contract
byte-for-byte. The realistic, correctness-first lever is:

> A **process-thread-local slab pool with a free-list** for the
> fixed-size 16-byte `ConsCell`. Allocation bump-pointers within a slab
> (or pops a recycled cell off the free-list); free returns the cell to
> the free-list (memory stays in slabs, recycled). This eliminates the
> global-allocator round-trip (the sieve cost) with the EXACT same
> per-cell alloc/free RAII shape `Box` has today.

This is the "C4 first slice" the brief sanctions ("the arena allocator +
the safe-fallback wiring, with the collection as a follow-on"). The
copying collector is section 7.

---

## 1. The slab-pool design (the landed first slice)

### 1.1 Shape

`ConsCell` is a fixed-size, 8-aligned, 16-byte POD-shaped struct (two
`Term` words). A fixed-size pool allocator is the textbook fit:

- A **slab** is a `Box<[MaybeUninit<ConsCell>; SLAB_CELLS]>`: one
  global-allocator call per slab, amortising the malloc cost across
  `SLAB_CELLS` cons cells (`SLAB_CELLS = 4096` -> one malloc per 64 KiB
  of cons cells vs one malloc per 16 bytes today: a 4096x reduction in
  allocator traffic on a list-heavy workload).
- A **bump cursor** within the current slab hands out fresh cells in
  sequence (a pointer increment, the cheapest possible alloc).
- A **free-list** threads recycled cells: a freed cell's first word
  stores the previous free-list head (a cell is >= 8 bytes, so it can
  hold a pointer), LIFO. Allocation pops the free-list first (hot cache
  line), falling back to the bump cursor, falling back to a new slab.
- Slabs are **retained for the thread's lifetime** (never returned to
  the global allocator individually). This is the deliberate trade: a
  list-heavy process holds its high-water-mark of slabs. Bounded by the
  process's peak live-cons count; a copying collector (section 7) is
  what reclaims slab memory in bulk. For v0.6's single-tenant posture
  this is acceptable (and the pool is dropped wholesale when the thread
  ends).

### 1.2 Why thread-local, not per-`ProcessHeap`

Cons cells are allocated by `Term::cons`, which has **no `&ProcessHeap`
in scope**; it is a free function on the foundation type, called from
the interpreter hot path (`put_list`), from BIFs (`++`, `tuple_to_list`,
string builders), and from `dreamvm-term`'s own internals. Threading a
heap handle through every cons construction is the whole-VM ownership
flip section 7 defers. A **thread-local pool** keyed to the scheduler
thread is the seam that requires zero signature changes:

- Each scheduler thread owns one pool; a process runs on one scheduler
  thread at a time (`ProcessHeap` is already `Send + !Sync` for exactly
  this reason: `heap.rs` "owned and accessed exclusively by the
  process's scheduler thread").
- A cons cell allocated on thread A and freed on thread B (possible via
  the message-passing deep-copy path, which clones the term onto the
  receiver) is handled by the **pool-tagging discipline** in section 3:
  every cell carries the id of the pool that owns it, and free routes
  the cell back to its owning pool's free-list (or, cross-thread, to a
  lock-free remote-free stack drained by the owner). The first slice
  takes the **simpler correct** path: cross-thread frees fall back to
  the global allocator's `dealloc` for that cell (correct, just not
  pooled); see section 3.3. Pure RAII correctness with a fast common
  case (same-thread alloc+free, which is the sieve case: one process,
  one thread, alloc and free both local).

### 1.3 The feature gate (ADR 0009)

The slab pool is `unsafe` (raw slab pointers, free-list provenance,
manual `dealloc`). Per ADR 0009 it lands behind a per-crate
default-OFF feature:

```toml
# crates/dreamvm-term/Cargo.toml
[features]
default = []
# ADR 0009 perf gate: pool cons cells in a thread-local slab + free-list
# instead of one global-allocator Box per cell. Default OFF; the safe
# Box path is canonical until measured benchmark evidence justifies the
# flip. Identical observable behaviour on both paths (RAII Drop semantics
# preserved); the difference is allocator traffic only.
unsafe-cons-arena = []
```

`cons_alloc` / `cons_take` in `tagged.rs` `#[cfg]`-select the pool path
or the `Box` path. The PUBLIC API (`Term::cons`, `Drop`, `Clone`,
`into_owned`) is byte-identical on both; ADR 0009 section 3.

---

## 2. The unsafe kernel surface (`cons_pool.rs`)

The pool lives in a new `#[allow(unsafe_code)]` module
`crates/dreamvm-term/src/cons_pool.rs`, gated `#[cfg(feature =
"unsafe-cons-arena")]`. It mirrors `tagged.rs`'s discipline: the
smallest possible `unsafe` surface behind safe wrappers, each `unsafe
fn` carrying a `# Safety` contract, Strict/Exposed Provenance, Miri in
CI.

The kernel surface (every `unsafe` is here, nowhere else):

| fn | safety contract | what it does |
|----|-----------------|--------------|
| `alloc_cell(head, tail) -> *mut ConsCell` | none (safe entry; internally unsafe) | pop free-list / bump / new-slab; writes the cell; returns an 8-aligned exposed pointer |
| `free_cell(*mut ConsCell)` | ptr came from `alloc_cell`, freed once, never used after | reads head/tail out (RAII drop of the two `Term`s happens in the caller via `cons_take`), pushes the slot onto the free-list |
| `Slab::new()` | none | one `Box<[MaybeUninit<ConsCell>; N]>` allocation |

`cons_alloc` (the `tagged.rs` facade) becomes, under the feature:

```rust
pub(crate) fn cons_alloc(head: Term, tail: Term) -> u64 {
    let ptr = cons_pool::alloc_cell(head, tail);   // *mut ConsCell, exposed
    (ptr.expose_provenance() as u64) | TAG_CONS
}
```

`cons_take` becomes:

```rust
pub(crate) unsafe fn cons_take(w: u64) -> (Term, Term) {
    let ptr = cons_ptr(w);                         // with_exposed_provenance_mut
    let cell = ptr.read();                          // move head/tail out
    cons_pool::free_cell(ptr);                      // recycle the slot
    (cell.head, cell.tail)
}
```

The provenance discipline is identical to `tagged.rs`: the slab's
backing allocation exposes its provenance once (when the slab is
created), every cell pointer is derived from the slab pointer (so it
carries the slab's provenance), and recovery at `cons_ptr` uses
`with_exposed_provenance_mut`. No int-to-ptr cast. Miri
(`cargo +nightly miri test -p dreamvm-term --features unsafe-cons-arena`)
validates the round-trip and the no-UAF free-list discipline.

---

## 3. Correctness invariants (the gates that must hold)

### 3.1 RAII byte-equivalence

Both paths free a cell exactly when its owning `Term` drops, and the
two contained `Term`s (head, tail) are dropped by the same iterative
spine-walk in `drop_word`. The pool path changes WHERE the 16 bytes go
(free-list vs global allocator), NOT WHEN the head/tail `Term`s drop.
The golden-vector oracle and the full differential prove observable
equivalence.

### 3.2 The freed-cell-as-free-list-node aliasing rule

A freed cell's first word is reused as the free-list `next` pointer.
This is sound because: (a) the head/tail `Term`s are moved OUT (via
`ptr.read()`) before the slot is pushed, so no `Term` `Drop` runs on
free-list-resident memory; (b) `alloc_cell` overwrites both words before
returning, so a recycled cell never exposes a stale `next` pointer as a
`Term`. Miri's aliasing model checks this.

### 3.3 Cross-thread free (the message-passing path)

Message send deep-clones the term onto the receiver's heap (so the
*receiver's* cons cells are allocated on the receiver's thread pool,
correct). The SENDER's original cells are freed on the sender's thread
(local, correct). The only cross-thread case is a `Term` that outlives
the thread that allocated it and is dropped on another thread. The first
slice handles this with a **same-thread guard**: each slab records the
`ThreadId` that owns its pool; `free_cell` checks the current thread
against the cell's owning-pool id (recovered via a slab-header back-
pointer). If they match (the sieve case, and the overwhelming common
case), recycle to the free-list. If not, fall back to a direct global
`dealloc` of that single cell's slot is NOT possible (the cell is inside
a slab, not its own allocation), so the cross-thread case instead
pushes onto a `Mutex`-guarded (or lock-free Treiber) **remote-free
stack** on the owning pool, drained on the owner's next `alloc_cell`.
For the first slice, the remote-free stack is a `Mutex<Vec<*mut
ConsCell>>` (simple, correct; the lock is only taken on the rare cross-
thread drop). This keeps every cell's memory inside its owning slab for
the slab's lifetime: no leak, no double-free, no UAF.

**Simplification taken in the landed slice:** to keep the first slice's
unsafe surface minimal and provably correct, cross-thread-allocated
cells are tracked by a slab-owning-`ThreadId` stamp and the remote-free
stack; the common single-thread sieve path never touches it.

### 3.4 No change to `ProcessHeap`

`dreamvm-gc` is untouched by the first slice. The pool is below the GC's
abstraction: the GC still promotes/drops whole `Term` values; those
`Term`s' cons cells now come from the pool instead of `Box`, invisibly.
This is why the first slice is landable in isolation.

---

## 4. The measurement gate (ADR 0009 section 5)

ADR 0009 requires a measured gain on a realistic workload before the unsafe
default flips on. The workload is **sieve** (the named v0.6 perf-bar
workload whose residual C4 targets). The evidence is captured in the
commit body and section 6 of this doc: `scripts/perf-throughput.sh`
(or the focused sieve timing) before vs after, on the SAME release
build harness, same host, same fixture.

If the slice shows a gain worth the unsafe code on sieve, the feature stays
default-OFF (per ADR 0009 the operator opts in) but the ADR-0009 evidence is
banked and the flip-the-default decision is a follow-on once CI runs both
matrix legs green. Otherwise the feature stays gated-off and this doc records
the measured delta + the projected full-arena gain.

---

## 5. CI matrix (ADR 0009 section 7)

Two legs for `dreamvm-term`:

- `--no-default-features` (or default): the safe `Box` path.
- `--features unsafe-cons-arena`: the pool path.

Both run `cargo test -p dreamvm-term` green; the pool leg also runs
`cargo +nightly miri test -p dreamvm-term --features unsafe-cons-arena`.
The golden-vector oracle and the differential run on both.

---

## 6. The landed slice's measured result

Measured on this host (release builds, sieve N=2000, the named v0.6
perf-bar workload C4 targets; 15 interleaved reps each, median wall):

| path | median wall | vs baseline |
|------|-------------|-------------|
| BASELINE (safe `Box` per cons) | ~530 ms | baseline |
| POOL (`--features unsafe-cons-arena`) | ~256 ms | **51.7% faster (2.07x)** |

This is the ADR 0009 evidence. The DREAM-side
sieve COMPUTE (subtracting the ~4 ms boot floor) drops ~520 ms -> ~250 ms,
moving sieve's ratio vs C BEAM from ~1043x toward ~510x, the single
biggest sieve move since N3 step 4.

Correctness: sieve output is byte-identical between the two paths
(`diff` clean). Non-cons workloads do not regress (fib, which allocates
no cons cells, is flat within noise; factorial, bignum-bound, is
flat/slightly better), expected, since the pool only changes the cons
allocation path.

### The hot-path lesson (recorded so the collector follow-on inherits it)

The FIRST pool draft was *slower* than `Box` (~666 ms vs ~523 ms). Two
per-cons-operation costs killed it:

1. a `Mutex` lock on the remote-free stack on EVERY allocation (to drain
   pending cross-thread frees), and
2. a `std::thread::current().id()` call on EVERY free (to decide local vs
   remote).

The fix is the design above: an `AtomicBool` `has_remote` flag gates the
drain (the `Mutex` is touched only when a cross-thread free is actually
pending, never on the sieve hot path), and ownership is decided by the
cell ADDRESS against the local pool's slab ranges (a couple of integer
compares, no syscall) instead of the freeing thread's id. The
cross-thread path (registry lookup + lock) is `#[cold]` and never on
the common single-process single-thread path. Per-cons-op cost must be
counted in integer ops, not locks or syscalls; a copying collector that
adds per-cell bookkeeping must hold the same bar.

### Miri / provenance posture (no new concern introduced)

`cargo +nightly miri test -p dreamvm-term --features unsafe-cons-arena`
passes (all cons_pool tests + the end-to-end `Term` list build/clone/drop
integration test): no UAF, no double-free, no aliasing violation in the
free-list / slot-union discipline. The pool path emits the SAME
`integer-to-pointer cast` advisory the existing N3 boxed `tagged.rs`
kernel already emits under default (permissive-provenance) Miri; it
inherits `cons_ptr`'s `with_exposed_provenance_mut` round-trip, paired
with `expose_provenance()` at pool allocation (the exact idiom
`tagged.rs`'s module docs sanction: "Exposed provenance is the only sound
round-trip"). No NEW provenance hazard is added; the project's Miri gate
is the default permissive mode (strict-provenance is unsupported for the
N3 kernel by design, predating this chunk).

---

## 7. The deferred copying-collector follow-on (the real "arena GC")

The full OTP-faithful design the brief's framing describes (the arena
OWNS cons memory, a copying collection compacts live cells, the tagged
pointer is into a GC-managed region, GC roots record addresses, liveness
is an O(1) pointer-range test) is a **separate, larger chunk** because
it requires flipping the whole-VM ownership model off RAII:

1. `Term` stops owning its cons subtree; `Term::Drop` becomes a no-op
   for cons (the arena frees in bulk at GC time).
2. The message-passing path, ETF encode/decode, persistent-term, ETS,
   and every place that moves a `Term` across a heap boundary must
   copy-into-target-arena instead of relying on `Clone`/`Drop`.
3. `ProcessHeap` becomes the arena owner: `gc_minor`/`gc_major` forward
   live cons pointers and reclaim dead slabs, replacing the current
   `Vec<Term>` structural-liveness model with a real reachability trace.
4. The liveness check flips from structural `=:=` (the current
   `HashSet<&Term>`) to pointer-identity reachability from roots.

That is the genuine "copying GC" milestone. It is deferred with a real
engineering reason (it is a whole-VM ownership flip, multi-chunk, and
must not land half-working), NOT "we'll get to it later" hand-waving.
The first slice banks the malloc-elimination win that is the bulk of
sieve's measured allocation cost; the copying collector banks the
GC-spine-traversal residual on top. Sequencing the slab pool first
de-risks the collector: the pool proves out the cons-pointer-into-a-
managed-region representation and the Miri provenance discipline before
the ownership flip raises the stakes.

When the collector chunk is scheduled it gets its own ADR amendment (it
changes the GC's correctness model, an ADR-0008-differential-gated
change) and consumes this slab pool as the allocation substrate.

The copying collector now ships behind `dreamvm-gc/unsafe-arena`; the
`dreamvm` facade and CLI enable it by default. Its current ownership, root,
copying, and verification contracts live in `docs/crates/dreamvm-core-heap.md`.

---

## 8. Sequencing / non-overlap

C4 confines itself to `dreamvm-term` (the pool + the `cons_alloc`/
`cons_take` seam). It does NOT touch `dreamvm-gc`'s `ProcessHeap` (first
slice), the interp `seq_trace` area, or any identity type. The parallel
lanes (N3-BIF-audit, seq_trace-events, migration-design) are
crate-disjoint or behind the public `Term` API, which the pool does not
change.

---

## 9. Cross-thread teardown UAF: diagnosed, then RESOLVED (default ON)

The 2026-06-13 default-flip session first BLOCKED on a cross-thread teardown
UAF; a follow-on session made the slab-lifetime model sound and flipped the pool
ON by default. This section keeps the diagnosis (it is the load-bearing context
for the design) and then records the resolution.

### The blocking diagnosis (historical)

The first default-flip ran the full ADR-0009 default-on evidence battery against
the pool-on-by-default build (an opt-out `safe-cons-box` feature reverting to the
`Box` path). The `dreamvm-term`-scoped gates all passed, but the **full ADR-0008
workspace differential aborted**: `cargo test --workspace` failed
deterministically in `dreamvm --test dets_probe` with a `double free or
corruption (out)` (glibc) / non-unwinding panic at `core/src/ptr/unique.rs:88`:
heap corruption. The same test was **green on the `safe-cons-box` (Box)
path**, isolating the cause to the slab pool.

#### Root cause: the slab storage lifetime is tied to the thread, but cons cells outlive it

The backtrace lands at SCHEDULER TEARDOWN: `Scheduler::drop` ->
`ProcessTable::drop` (a `HashMap<Pid, Process>`) -> each `Process`'s
`ProcessHeap` (`Vec<Term>`) -> `Term::drop` -> `cons_take` -> `free_cell`.

`dets_probe` runs its `BootExecutor` on a `std::thread::scope` /
`spawn_scoped` worker thread, while the `Scheduler` is created and dropped on
the main test thread. The sequence that corrupts the heap:

1. The worker thread allocates cons cells from ITS `thread_local! POOL`
   (slab `Box` storage owned by that thread's `Pool`).
2. The worker thread exits -> its `thread_local` `Pool` is **dropped** ->
   every slab's backing `Box<[Slot; N]>` is **freed**.
3. The `Process` heaps (holding `Term`s whose cons cells lived in that
   now-freed slab storage) are owned by the `Scheduler` on the MAIN thread,
   so they are still alive.
4. `Scheduler::drop` on the main thread drops those `Term`s; `free_cell` runs
   on cells whose backing slab memory was already freed in step 2. The
   `owns(addr)` check misses (not local), `push_remote` consults the registry,
   and the write `(*slot).next = ...` lands in freed memory -> UAF /
   double-free.

This directly contradicts section 1.1's "Slabs are retained for the thread's
lifetime ... dropped wholesale when the thread ends" and section 1.2's
implicit assumption that a thread's pool outlives every cell it allocated. It
does not: a cons cell reachable from a cross-thread-owned structure (the
`ProcessTable`, the message-passing path, any `Term` moved to another thread's
ownership) **outlives the allocating thread's pool**, and the slab `Box`
storage is freed out from under it.

#### Why the original gates did not catch it

- The `cons_pool` unit `cross_thread_free_routes_to_owner` test keeps the
  PARENT (owning) thread, and thus its pool's slabs, alive across the
  child's free, so the slab storage is never freed early. The real hazard is
  the inverse: the ALLOCATING thread dies first, then the cell is freed.
- Miri ran `-p dreamvm-term` only; the corrupting interaction is cross-crate
  (term cells owned by a `dreamvm-process` heap inside a `dreamvm-sched`
  scheduler, torn down across a thread boundary) and never appeared in a
  term-only test binary.
- The original CI leg also ran `-p dreamvm-term` only, so even feature-on CI
  would not have surfaced it. The differential that catches it is the FULL
  workspace test with the pool selected, which is exactly what default-on makes
  the standard `cargo test --workspace` path.

### The resolution: Arc-owned, live-cell-counted slabs (default ON)

The fix **decouples slab storage lifetime from thread lifetime**: a slab lives
until the LAST cell allocated from it is freed, not until the allocating thread
ends.

- **`Arc`-owned storage.** Each slab's backing array (`Box::into_raw` -> a raw
  base pointer in `SlabStore`) lives behind an `Arc<SlabStore>` held by BOTH the
  owning thread's `Pool` (the local fast path) AND the process-global `registry`.
  A thread death drops the pool's `Arc` but the registry's `Arc` keeps the
  storage alive. The storage is freed (the registry entry removed -> last `Arc`
  dropped -> `SlabStore::Drop` reconstitutes and frees the `Box`) only when the
  slab is fully drained after its pool is gone, on whichever thread runs the
  last free, never the dead allocating thread.
- **Live-cell counting, split to keep the hot path atomic-free.** A per-cons
  atomic increment/decrement was tried first and **erased ~40% of the sieve win**
  (2.0x -> 1.26x): the lock-free, atomic-free hot path is load-bearing. So while
  the pool is alive (its owning thread the sole mutator) the live count is a
  PLAIN `usize` on the pool-local `Slab`: `+1` per alloc, `-1` per local free,
  no atomic, no lock. The shared `SlabStore::post_drop_live` atomic is written
  exactly ONCE, at `Pool::drop`, which publishes each slab's settled count and
  flips `pool_alive`. Only the cold cross-thread teardown path (a cell freed
  after its pool is gone) touches the atomic: it decrements `post_drop_live` and
  reclaims the slab at zero.
- **Race-free transition.** The alive/dead decision in `free_remote` and the
  count-publish + `pool_alive` flip in `Pool::drop` both happen UNDER the owner's
  `remote_free` `Mutex`, so a cross-thread freer sees a consistent snapshot:
  either the pool is alive (push to the remote-free stack; the owner settles the
  plain count on drain) or gone (decrement the published atomic). Each free is
  accounted exactly once; the slab is reclaimed exactly once.
- **The `FreeLink{next, slab_idx}` slot layout** carries the owning slab index in
  the free-list link, so a free-list pop finds its slab in O(1) (to bump the
  plain count) without an address scan; this is why the new pool is even
  marginally faster than the first slice (which scanned slab ranges on free).

#### Gates cleared (the resolution's evidence)

- `cargo test -p dreamvm-term` (default = pool) green incl. the five `cons_pool`
  tests and the golden-vector oracle; `--features safe-cons-box` (Box path)
  green with an identical golden oracle, behaviourally identical.
- **`cargo test --workspace` (default = pool) green, including `dreamvm --test
  dets_probe`**, the exact differential that aborted before. This is now the
  standard preflight path, so the gate runs on every push.
- `cargo +nightly miri test -p dreamvm-term cons_pool` green, including the new
  `allocating_thread_dies_first_then_freed_elsewhere` regression test that
  reproduces the teardown hazard at the pool layer (allocate a batch spanning a
  slab boundary on a worker, let the worker + its pool die, THEN free every cell
  from another thread). No UAF, no double-free, no aliasing violation.
- **Sieve N=2000 (release, 15 interleaved reps, median wall): Box 516 ms ->
  pool 233 ms = 2.21x (54.8% faster)**, the ADR 0009 evidence; the
  pool is now active in default builds.

Default is therefore **ON**: the pool is the default cons path; the `Box` path is
the `safe-cons-box` opt-out. Sections 1.1/1.2's thread-lifetime slab-retention
claim was the specific unsound assumption; it is superseded by the Arc-owned,
live-counted model above. The full OTP copying collector (section 7) has since
shipped behind `dreamvm-gc/unsafe-arena`, enabled by default in the `dreamvm`
facade and CLI.
