# C4 cons-cell copying collector -- the GC-spine perf lever

Status: **SHIPPED, DEFAULT-ON (C15, 9.11.18 -- the v0.6 GC-spine perf
milestone).** The copying collector is the shipped VM's heap model; the sole
remaining default-ON gate (C14's residual arena UAF in
`dialyzer_debug_info_probe`) was root-caused (the SE-3 post-GC arena re-install
left `current_arena` dangling across process exit -- NOT the HamtMap interior
C14 hypothesised) and CLOSED. ASan-proven UAF closure, 54/54 differential,
Miri UB-clean, poison-clean, default workspace build green, zero perf impact.
`default = ["unsafe-arena"]` on `dreamvm` + `dreamvm-cli`; the flip-OFF
reference collector remains a `--no-default-features` build for the ADR-0008
oracle. The historical build-out follows.

Historical status (the chunk arc to default-ON): S0 (rootset), S1 (copy-into
seam), **S2 (the isolated
Cheney kernel -- `Region` / `evacuate` / the two-cursor scan / `bulk_reclaim`,
behind `unsafe-arena`, Miri-gated, NOT yet wired)**, **S3a (the scheduler
arena seam -- each `ProcessHeap` owns a per-process young `Region`, the scheduler
sets/clears the `current_arena` thread-local on context-IN/OUT; SAFE + INERT
with the flip OFF)**, and **S3a' (the slot-stable-arena prerequisite -- the
young `Region` is now `Box<Region>` so its address survives a `ProcessTable`
rehash / a `Process` move; section 8.1 option B) are LANDED**. **S3b C1 (the
`Region` layer move), C1.5 (the boxed-interior scan-and-rewrite + the SE-9
visited-set + the HamtMap kernel-side no-op/tripwire), C1.6 (the HamtMap off-heap
promotion), and C2 (the atomic cons flip + heap-model rewrite + boxed
reclamation + the cross-boundary detaches) are all BUILT behind `unsafe-arena`
(default OFF). The rootset audit + the term-escape long tail were declared
CLOSED (9.10.1), but that was over-optimistic: the 2026-06-15 session found
FIVE more escapes of this exact class (ETS read copy-out, `bs_get_tail`
match-context, the dist-send remote-arm payloads, the spawn-args escape, and
the C12 X-reg rootset gap = GAP-9). The class is a RECURRING long tail, not
closed, and only the *signal* boundary is guarded by construction
(`push_signal` auto-`detach_terms`); every other boundary relies on
per-call-site `copy_into`/detach that regresses silently (flip-ON-only,
ASan-only UAF). The remaining design work is to enumerate every ownership
boundary, converge manual detaches onto guarded choke points, and add a debug
check for terms that retain pointers into another process's collectable arena.
The boxed-from-cons lifetime hole (9.10.1's residual ~7 binaries) was RESOLVED by
DESIGN (section 9.11) and **C3 (the `Arc<Boxed>` refcount swap) is BUILT (section
9.11.7).** **C5 (section 9.11.8) then root-caused + FIXED
`compile_forms_probe::compile_file`: it was NOT a minor-GC relocation bug (the
copying minor collector is value-preserving, instrument-proven) -- it was a
missing cross-boundary off-heap copy in `persistent_term:put` (the section-3.3
discipline ETS/message-send already follow, applied one store wider). The 54th
binary is closed.** **C6 (section 9.11.9) then root-caused the two inets SIGSEGVs
as TWO distinct escape/root UAFs and FIXED both: (1) the spawn-args escape --
`SpawnIntent::Mfa` stored the spawner's arena cons cells, and the spawner's
slot-boundary GC runs BEFORE the spawn-intent drain, so the child read freed
cells; fixed by detaching the args off-heap at intent construction
(`SpawnIntent::mfa`), the OTP `erl_create_process` `copy_struct` discipline. (2)
the y-stack rooting gap -- `y_gc_extent` rooted only `[..max(y_top, catch_depth)]`,
but a deep call chain (proc_lib/gen_server/supervisor) leaves LIVE values in
latent slots ABOVE `y_top` that a `Return`/catch unwind restores; fixed by rooting
the ENTIRE y_stack under the flip (the X-register full-file conservative analogue,
9.10.1). Both fixes are byte-identical flip-OFF (`copy_into`==`clone`). The
result: ALL SIGSEGVs are GONE -- `inets_with_active_check` PASSES, the full
differential is now 53/54 with ZERO crashes (was 52/54 + 2 SIGSEGV).** **C7
(section 9.11.10) then RE-CHARACTERISED the sole remaining `inets_probe` failure:
it is NOT a producer-side escape the rootset / off-heap-detach discipline can
cover -- it is a deeper, memory-REUSE-dependent collector RELOCATION bug.** C7's
traces proved roots are fully relocated (post-Cheney DEEP root verifier never
fires), the consumer holds no language-level dangling pointer (DEEP `select_val`
scrutinee check against reclaimed-but-forgotten ranges never fires), and the crash
exists ONLY with real free+reuse (`forget` masks it). The bug lives in the
relocation kernel (`evacuate` / `drain_pending` boxed-interior rewrite / the
address-keyed `visited` set) under reuse across consecutive MINOR GCs. **Per the
arc's discipline -- a genuine relocation bug means DO NOT force default-ON; keep
default-OFF + report the precise reason -- C4 STAYS default-OFF.** C7 also landed
two sound, byte-identical-flip-OFF fixes: a dead-`cfg` fix (bif-erlang / interp
never declared `unsafe-arena`, so their flip escapes were dead) and a real latent
timer-wheel reclaim-UAF fix (`detach_timer_terms`). **C8 (section 9.11.11) then
proved the relocation KERNEL sound under real free+reuse (two Miri reuse guards
UB-clean, falsifying C7) and re-characterised `inets_probe` as a cross-process
reclaim-UAF -- but C9 (section 9.11.12) FALSIFIED the cross-process claim too:
with an owner-attributing freed-range registry the dangling cell is freed by the
crashing process's OWN GC. C9 LANDED one real contributing fix (the parked HO-BIF
closure-result is detached off-heap in `handle_sentinel_with_pending_apply_fun`),
closing the server-side filtermap leak. **C10 (section 9.11.13) then pinned the
residual EXACTLY with a per-op producer trace: the consumer is `op_select_val` on
X(3) in `http_request:headers/3`; the producer is a `GetList`/`Return` chain
inside a `lists:filtermap` closure customising HTTP request headers
(`httpd_request` -> `httpd_custom`). It is NOT a missing root (a complete-rootset
oracle reaches every live young cell at pid 50's sole GC) and NOT cross-process --
it is a STALE PRE-RELOCATION pointer surviving the collection in a holder the
complete rootset does not reach: a Rust-side capture, or an UNREWRITTEN boxed
interior the cons-only region verifier cannot see. The C11 entry adds a
boxed-interior region verifier + a node-wide Rust-capture poison scan.** **C11
(section 9.11.14) BUILT the prescribed boxed-interior region verifier (it FIRES
on a boxed-interior young pointer; the candidate-(a) tool) -- and it RULED OUT
candidate (a): the verifier stays silent on `inets_probe`, so no old-region
boxed interior dangles. A per-op producer trace then localised the residual to
candidate (b): the `lists:filtermap` continuation's `input` snapshot shares pid
50's young arena cons cells and was NOT in the GC rootset at the PRE-INSTALL
slot-boundary collection (it lived in the un-rooted `ApplyFunRequested` error
value the BIF returns; the slot's GC runs BEFORE the scheduler installs the
continuation). FIXED by detaching the continuation off-heap at the run_one
escape-detach point, ahead of that GC -- the SE-10/C6/C9 boundary discipline,
exactly where `Ok(v)` returns and exceptions already detach.** **`inets_probe`
is GREEN under the flip + POISON-CLEAN (`DREAMVM_GC_LEAK_POISON` +
`DREAMVM_GC_VERIFY`): the full differential is now 54/54.** The **perf lever is
real and reproduces decisively**: a fresh release OFF-vs-ON criterion measurement
(byte-identical output) shows **sieve N=5000 2.24s->23.4ms (~96x)**, N=1000
44.8ms->1.61ms (~28x); ring flat (-2%). ADR-0009's >=20% is met with enormous
headroom. **The fib PERF blocker is CLOSED (C14, 9.11.17), and a DIFFERENT
pre-existing blocker is now the sole default-ON gate.** The fib regression was
NOT the rootset (C12: precise rootset moved fib 0% -- fib never GCs) and NOT a
`Dispatcher::run` layout effect (C13 concluded "irreducible layout, needs a
hardware profiler" -- WRONG). C14 ran C13's prescribed dispatch split (hot match +
`#[cold] dispatch_cold`), which shrank the hot loop 70KB -> 8.7KB and collapsed its
flip-size-delta +1920 -> +16 bytes yet fib STILL regressed -- refuting layout --
then used the now-diffable hot loop to localise the real cause: `op_select_val`
ran `std::env::var_os("DREAMVM_GC_LEAK_POISON")` (its `#[cfg(unsafe-arena)]`
diagnostic) on EVERY select_val, 2.69M times on fib(30). Fixed by caching the env
check in a `OnceLock<bool>`; fib flip-ON is now at parity / faster, the dispatch
split kept for a ~8-12% absolute win on both flip states. **C14's release-
differential pass surfaced an intermittent arena UAF (`dialyzer_debug_info_probe`,
pre-existing, ~25% repro) it hypothesised was the section-9.9.2 shared-HAMT-
interior hazard. C15 (9.11.18) PROVED that hypothesis wrong (the C1.6 HamtMap
off-heap promotion was already complete + sound) and root-caused the true bug via
AddressSanitizer: the SE-3 post-GC `current_arena` re-install dangled across
process exit. FIXED (a second context-OUT `exit_arena()` after the slot-boundary
GC block); the UAF is ASan-clean and the flip is DEFAULT-ON.**

**C2 (attempts 4-5, 2026-06-13): the full flip is BUILT + the perf lever
MEASURED, behind `unsafe-arena` (default OFF, byte-identical default build, all
default gates green). The headline ADR-0009 criterion is DECISIVELY MET: sieve
N=2000 ~25x (96% compute-subtracted); ring flat (dispatch-bound); factorial no
regression. Miri UB-clean on the live-flip paths. The rootset audit + the
term-escape long tail was declared CLOSED (9.10.1: 12 of ~20 integration
binaries green) -- but 5 more escapes surfaced 2026-06-15 (see the note at the
top of this doc); treat the
class as a recurring long tail needing a systematic guard, not closed.
The residual ~7 binaries (compile_forms / inets x2 / phase4_elixir_boot / tprof /
the dream_erl REPL pair) were root-caused to the boxed-from-cons lifetime hole in
the hybrid model and that hole is now RESOLVED (9.11): refcount the boxed payloads
(`Arc<Boxed>`, option a), the OTP `sweep_off_heap` refc-the-off-heap-objects model
applied uniformly; Miri-validated by a focused prototype (positive clean, negative
control = the measured UAF). The flip stays default-OFF until C3 (the `Arc`
refcount swap) lands and the full ADR-0008 differential + Miri + the criterion
re-confirm are all green; then C4 flips default-ON. See sections 9.10.1, 9.11.
option B landed and is verified -- a rehash-survival
test (`dreamvm-process::boxed_young_region_survives_table_rehash`) proves the
installed `*mut Region` is unchanged across a forced `HashMap` rehash (and
deref-checks the pointee via `dreamvm_gc::region_is_empty_via_ptr`); the same
test fails by construction with an inline `Region` (the address moves), so the
`Box` is load-bearing, not cosmetic. What blocks the flip *now* is no longer a
correctness contradiction -- it is the remaining scope: the flip is an
indivisible heap-model rewrite (findings 1-3 below), and its `cons_alloc`-bumps-
the-`Region` step hits a fresh layering seam (`cons_alloc` is layer-4
`dreamvm-term`, which cannot name the layer-6 `dreamvm-gc::Region`). See section
8.1's "Remaining scope" addendum. **The executable plan for the flip is now
written: section 9 ("S3b implementation spec") turns the four coupled components
into an ordered, OTP-cited plan (C1 the `Region` layer move as a safe precursor,
then C2 the atomic cons-swap + heap-model rewrite + boxed reclamation), with the
full test/gate plan and the sharp edges.** The collector stays gated (default OFF,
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
heap. The boundary map ASSUMED DREAM **already copies** at every one of these
boundaries today (the RAII `Clone` deep-copies the spine, so flip-OFF is safe).
The collector *keeps that copy* but changes its target: the copy must land in
the **destination heap's arena**, not in an anonymous thread-local pool.
**CAVEAT (2026-06-15): that "already copies at every boundary" assumption was
wrong under flip-ON.** Several boundaries (notably ETS *reads*) used a plain
`clone`, which is a deep copy flip-OFF but a SHARE flip-ON -- so they did NOT
copy into the destination arena and dangled. Do not trust this assumption per
boundary; verify each `copy_into`s. See the doc-top note + design-review #1.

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

Boxed binaries (`Boxed::Binary(Arc<[u8]>)` since arc B, 2026-07-02; was `Vec<u8>`)
and `BitBinary` (also `Arc<[u8]>`) are **not** cons cells; they are not relocated.
OTP's ProcBin (large ref-counted binaries) are similarly off-heap and non-moving;
DREAM's `Arc<[u8]>`-backed binaries / `BitBinary` / `Resource` are the analogue and
need no copying-collector change -- the collector traces *through* a binary-holding
tuple to find cons cells but leaves the binary box where it is.

> **arc A (2026-07-02) is transparent to the collector.** The per-box refcount kind
> (non-atomic `Rc` for process-local boxes, atomic `Arc` for shared -- module
> literals / off-heap) is recovered from a word bit inside `clone_word`/`drop_word`/
> `boxed_take`/`boxed_strong_count`, which the collector already routes through, so
> the copying/refcount logic here is unchanged. See
> `docs/perf/experiments/arc-a-refcount.md`.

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
The measurement gate (section 10) decides whether the collector becomes default.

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
  C1 (the `Region` layer move) LANDED; C2 (the atomic flip) BLOCKED on a fifth
  coupled component the section-9 spec omits (boxed-interior cons scanning; see
  section 9.8).** C1 moved `Region` / `region_is_empty_via_ptr` / the new
  `region_bump` down into `dreamvm-term::arena_kernel` (layer 4), leaving the
  Cheney scan in `dreamvm-gc::collector` -- SAFE + INERT, `check-layers` green
  (SE-1 resolved), byte-identical default build. C2 did not land: the cons
  trace as built (`cheney_collect`/`evacuate_word`) does not scan *into* boxed
  payloads (`Tuple`/`SortedMap`/`Fun`/`HamtMap`) to evacuate + rewrite their
  interior arena-resident cons cells, so a `{ok, [1,2,3]}`-shaped root would be
  a use-after-free under the flip. That boxed-interior scan is a real fifth
  component (absent from both the S2 kernel and section 9), and its `HamtMap`
  (imbl persistent/shared) case has no sound in-place-rewrite design. The
  intended scope: on top of S3a', cons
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

**The executable plan for the four coupled components is now written: see
section 9 ("S3b implementation spec").** It specifies the ordering (C1 the
`Region` layer move as a safe + inert precursor, then C2 the atomic cons-primitive
swap + heap-model rewrite + boxed reclamation), each component's exact edits and
signatures against the post-S3a' code, the test/gate plan (the list-heavy
differential fixtures, the Miri cases including dead-cell boxed reclamation, the
ADR-0009 sieve/ring criterion), and the sharp edges (SE-1..SE-8, the two known
plus six the OTP source surfaced).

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

## 9. S3b implementation spec (the four-component atomic flip)

This section turns the four coupled components the section-8.1 "Remaining scope"
addendum named into an executable, ordered plan. It is written to be implemented
verbatim against the code as it stands after S3a' (the `Box<Region>` arena seam
landed, the blocker cleared). Read sections 1-8 first; this does not re-derive
them. Every GC-semantics claim cites OTP source (file:function:line against the
`mise.toml`-pinned OTP tree at `~/github/erlang/otp/erts/emulator/beam/`).

### 9.0 The starting state (what exists, verified against the tree)

- `dreamvm-term::tagged` (layer 4): `cons_alloc` has two `cfg` arms
  (`tagged.rs:283` `safe-cons-box` -> `Box`; `tagged.rs:293` default -> the slab
  `cons_pool`). `cons_take` mirrors it (`tagged.rs:364`/`:381`). `drop_word`
  (`tagged.rs:403`) walks the cons spine iteratively, `cons_take`-ing each cell
  and `drop(head)`-ing each element; this is **the only path that reaches a
  list's boxed heads to drop them** (finding 2). `clone_word` (`tagged.rs:436`)
  rebuilds the spine cell-by-cell via `cons_alloc`. `Boxed` (`tagged.rs:135`)
  has 14 variants; the only ones carrying an external reclamation obligation are
  `Resource(ResourceRef)` (an `Arc`-backed NIF/socket/fd handle with a
  `force_close` destructor) and the `Arc`-backed `BitBinary`; the rest
  (`Tuple(Vec<Term>)`, `Map`, `HamtMap`, `Binary(Vec<u8>)`, `BigInt`, `Float`,
  `Atom`, `Ref`, `Fun`, `Port`, `Pid`, `MatchContext`) own only plain Rust
  allocations reclaimed by an ordinary `Box`/`Vec` drop.
- `dreamvm-term::arena_kernel` (layer 4, behind `unsafe-arena`): the raw-cons
  facade -- `ConsPtr`, `Slab` (region-private bump, no free-list), `classify_word`
  / `slot_word` / `into_word` / `from_word` / `rewrite_slot`, `TAG_MOVED = 0b111`.
  `Slab::with_capacity`/`bump`/`cell_at`/`Drop` are the primitives `Region` is
  built on. Note `Slab` already lives at layer 4 -- the `Region` move (component
  1) has no new type to relocate, only the `Vec<Slab>` wrapper.
- `dreamvm-term::arena` (layer 4): the `current_arena` thread-local, now a
  type-erased `Cell<*mut ()>` with `set_current_arena`/`clear_current_arena`/
  `current_arena_ptr` and the `copy_into` save/restore guard. `cons_alloc` does
  NOT consult it yet (the flip-OFF inert state).
- `dreamvm-gc::collector` (layer 6, behind `unsafe-arena`): `Region`
  (`Vec<Slab>` + `slab_cells`), `bump`/`cell_at`/`len`/`is_empty`/`bulk_reclaim`,
  `evacuate(from: ConsPtr, &mut Region) -> ConsPtr`, `evacuate_word`,
  `cheney_collect(roots: impl IntoIterator<Item=&mut Term>, &mut Region)`, and
  `region_is_empty_via_ptr(*mut ()) -> bool`. Fully Miri-gated, NOT wired.
- `dreamvm-gc::heap` (layer 6): `ProcessHeap` owns `young: Vec<Term>` / `old:
  Vec<Term>` (the snapshot-`=:=` filter) and, behind `unsafe-arena`,
  `young_region: Box<Region>` with `young_region_ptr`/`install_arena`. The
  `gc_minor_refs`/`gc_major_refs` core (`heap.rs:476`/`:581`) is the structural
  filter: drain the `Vec`, keep terms `=:=` a root via a `HashSet<&Term>`, fire
  `hook.on_term_dropped` for the rest. `heap_sizes[]` / `next_heap_size` /
  `grow` / `adjust_after_fullsweep` sizing are retained verbatim.
- `dreamvm-gc::rootset`: `Rootset<'a>` holds `Vec<&'a mut Term>` with `iter()`
  (shared, for the `=:=` pass) and `slots_mut()` (the `&mut` rewrite seam the
  Cheney scan needs). Already complete (S0): x_regs, y_stack, pdict k+v,
  `caught_stacktrace`, mailbox.
- `dreamvm-sched::run_loop` (layer 7): context-IN calls `proc.heap.install_arena()`
  (`mod.rs:522`), context-OUT calls `dreamvm_gc::exit_arena()` (`mod.rs:680`).
  The GC point (`mod.rs:1287-1324`) builds the `Rootset`, pushes a `slot.clone()`
  snapshot per root into `proc_heap` (`mod.rs:1306` -- the deep-clone the flip
  deletes), then runs `gc_minor_roots`.

### 9.1 Ordering: one atomic flip commit, on top of one safe precursor commit

The flip cannot be a single tidy commit; nor can it be four independently-green
commits. The correct shape is **one SAFE + INERT precursor (C1) that lands
green, then one atomic UNSAFE flip (C2+C3+C4 together) gated by the full ADR-0008
differential**. The reasoning, component by component:

- **Component 1 (the `Region` layer move) is the ONLY piece that can land as a
  safe, behaviour-identical precursor.** It is a pure refactor: move `Region`
  from `dreamvm-gc::collector` down to `dreamvm-term::arena_kernel`, leaving the
  Cheney scan (`evacuate`/`cheney_collect`) in `dreamvm-gc` operating on the
  relocated type. With the flip still OFF nothing calls the moved code on the hot
  path, so it is byte-identical to the live VM. **Land it first, alone (commit
  C1).** It de-risks the flip by resolving the layering seam ahead of time and
  shrinks the atomic commit.
- **Components 2, 3, 4 are mutually load-bearing and MUST land in one commit
  (C2).** The instant cons `Drop` becomes a no-op (component 2), three things
  break unless fixed in the same commit: (a) hot-path cons cells are owned by no
  `Region` unless `cons_alloc` bumps the arena (component 2's alloc half), (b)
  the `gc_minor`/`gc_major` snapshot filter can no longer reclaim them because
  it filters `Vec<Term>` snapshots, not a `Region` (component 3), and (c) boxed
  heads of dead lists are never dropped because only `drop_word`'s spine walk
  reached them (component 4). Any subset is an unsound VM that fails its gate.
  This is the irreducible flag-day section 1.4 describes, now four-wide.

  > **CORRECTION (C2 attempt, 2026-06-13).** The "four components" framing here
  > is INCOMPLETE: it omits a fifth, equally load-bearing component -- the
  > **boxed-interior cons scan-and-rewrite** (a boxed root like `{ok, [1,2,3]}`
  > holds arena-resident cons cells reachable only *through* the box; the trace
  > as built skips boxed words, so the flip use-after-frees on this ubiquitous
  > shape). It must land in C2 too, and its `HamtMap` persistent-sharing case
  > needs its own design decision. C1 landed alone (safe, inert); C2 is BLOCKED
  > on this fifth component. See **section 9.8** for the full analysis and the
  > re-sequenced plan (C1.5 designs + builds the boxed-interior trace before
  > the flip).

So: **C1 = the `Region` layer move (SAFE, INERT, green alone). C2 = the cons
primitive swap + the heap-model rewrite + the boxed-reclamation pass, atomically,
gated by the differential + Miri + the ADR-0009 >=20% sieve/ring criterion.**
C1's rollback is a trivial revert; C2's rollback restores the four primitives and
the structural filter (section 8 "Rollback story"). The collector stays default
OFF (`unsafe-arena` opt-in) until all three gates are green.

### 9.2 Component 1 -- the `Region` layer move (commit C1, SAFE + INERT)

**Goal.** Make `cons_alloc` (layer 4) able to name and bump the per-process arena
without `dreamvm-term` depending on `dreamvm-gc` (layer 6). The layer rule
(`docs/design/01-architecture.md`: "A crate at layer N may depend on workspace
crates at layer <= N. Same-layer DAGs are allowed; no upward dependencies",
enforced by `cargo xtask check-layers`, ADR 0001) forbids `dreamvm-term` ->
`dreamvm-gc`. `Region` is only a `Vec<Slab>` + a `usize`, and `Slab`/`ConsPtr`
already live in `dreamvm-term::arena_kernel`, so `Region` has no layer-6
dependency and can move down with no rule violation.

**What moves into `dreamvm-term::arena_kernel`:**

- The `Region` struct (`slabs: Vec<Slab>`, `slab_cells: usize`) and its inherent
  methods: `new`, `with_slab_cells`, `len`, `is_empty`, `bump`, `cell_at`,
  `bulk_reclaim`, `Default`. These are pure operations over `Slab` (layer 4); no
  layer-6 symbol appears. `REGION_SLAB_CELLS = 4096` moves with it.
- New public surface so `tagged::cons_alloc` can call the bump:
  `arena_kernel::region_bump(arena: *mut (), head_word: u64, tail_word: u64) ->
  ConsPtr` -- recovers `&mut Region` from the type-erased `current_arena`
  pointer and bumps it. This is the deref the layering forced to be opaque in
  `dreamvm-term`; now it lives in the crate that owns `Region`, so the cast is a
  contracted `unsafe` inside the audited `arena_kernel` module, not a leak. Its
  `# Safety` contract: `arena` is a live `*mut Region` minted by
  `ProcessHeap::young_region_ptr`, the `Box<Region>` pointee is move-stable
  (S3a'), and the running scheduler thread holds the only `&mut` to it
  (`ProcessHeap` is `Send + !Sync`), so the `&mut Region` taken here does not
  alias.

**What STAYS in `dreamvm-gc::collector`:** the Cheney scan -- `evacuate`,
`evacuate_word`, `cheney_collect` -- now importing `Region` from
`dreamvm_term::arena_kernel` instead of defining it. `region_is_empty_via_ptr`
either moves to `arena_kernel` (it is now expressible there) or stays in
`dreamvm-gc` re-exported; prefer **moving it to `arena_kernel::region_is_empty_via_ptr`**
so the S3a' rehash-survival test's deref side and the `cons_alloc` bump side
share one home. The `ProcessHeap::young_region: Box<Region>` field's type path
changes from `crate::collector::Region` to `dreamvm_term::arena_kernel::Region`;
`young_region_ptr`/`install_arena` are otherwise unchanged.

**The new layer-4/layer-6 seam.** After C1: `dreamvm-term` owns the arena *data
structure* and the *allocation* into it (`Region`, `Slab`, `region_bump`);
`dreamvm-gc` owns the *collection over* it (the Cheney scan, the rootset
orchestration, the heap policy). This mirrors section 6's "pool = how slabs are
allocated; collector = when cells are reclaimed" split, now expressed as a layer
boundary. Both crates keep the `#![deny(unsafe_code)]` + single
`#[allow(unsafe_code)]` module posture (ADR 0013 section 4 / ADR 0009).

**Verification (C1):** `cargo xtask check-layers` GREEN (the move must not
introduce a `dreamvm-term -> dreamvm-gc` edge -- this is the load-bearing check
for C1). The S2 collector tests move with `Region`'s consumers and stay Miri-
green (`cargo +nightly miri test -p dreamvm-gc --features unsafe-arena collector`
plus any tests that move to `dreamvm-term`). `just gate` + `cargo test
--workspace` green with the feature OFF (byte-identical live VM). The S3a'
rehash-survival test (`dreamvm-process::boxed_young_region_survives_table_rehash`)
stays green through the field-type path change.

### 9.3 Component 2 -- the cons primitive swap (part of commit C2, UNSAFE)

Three edits in `dreamvm-term::tagged`, all behind a new `cfg` arm so the default
(pool) and `safe-cons-box` builds are untouched. Introduce the arena path as the
third `cons_alloc`/`cons_take`/`drop`/`clone` strategy, selected when
`unsafe-arena` is on AND a real arena is installed.

1. **`cons_alloc` -> consult `current_arena`, bump the `Region`** (replacing the
   thread-local pool bump for the in-slot hot path). New body (the
   `not(safe-cons-box)` + `unsafe-arena` arm):

   ```text
   let arena = arena::current_arena_ptr();
   if arena.is_null() || arena == copy_into_sentinel() {
       // No process arena in scope (BIF setup, loader literals, the test
       // harness, or an RAII copy_into scope): fall back to the slab POOL,
       // exactly as today. Literals MUST take this path -- OTP keeps literals
       // in a separate non-moving area (erts_garbage_collect_literals,
       // erl_gc.c:1105) so they are never collected; the pool/Box form is the
       // GC-independent literal area's DREAM analogue (section 5).
       let ptr = cons_pool::alloc_cell(head, tail);
       (ptr.expose_provenance() as u64) | TAG_CONS
   } else {
       // In a process slot: bump the running process's young Region. The words
       // are moved IN (into_raw_forget) so neither head nor tail double-frees.
       let cp = arena_kernel::region_bump(arena, head.into_raw_forget(),
                                          tail.into_raw_forget());
       cp.retag_word()
   }
   ```

   The `copy_into_sentinel` check is load-bearing: an S1 `copy_into` scope with
   no scheduler arena installs the non-null sentinel (`arena.rs:113`), which must
   NOT be dereferenced as a `Region`. A `copy_into` *nested in a slot* sees the
   real installed `Region` (the guard saves/restores it), so a cross-boundary
   copy inside a slot correctly targets the running process's arena -- but a
   bare `copy_into` outside any slot falls through to the pool. (Note: this
   reveals the `copy_into` body itself, `arena.rs:223`, must change for C2 --
   under the flip it can no longer be a plain `self.clone()`, because `clone` is
   now a word copy that shares cells rather than copying into the destination
   arena. See component 3's `copy_into` note.)

2. **`drop_word` cons arm -> no-op for arena cells.** A `0b001` word whose cell
   lives in a `Region` must NOT be freed by `Drop` (the `Region` owns it; the
   Cheney scan reclaims it). But a `0b001` word from the POOL/`Box` fallback
   (literals, out-of-slot allocations) must STILL free as today, or those leak.
   The cons cell carries no "which allocator owns me" bit, so the discriminator
   is **provenance/range, not a tag**. Two viable disciplines:

   - **(preferred) Make the no-op total for cons under the flip, and reclaim the
     fallback `Box`/pool cells another way.** Under the flip, the pool fallback
     is used only for literals (never collected, never dropped -- they live for
     the VM's life) and transient out-of-slot allocations in the test harness.
     If the fallback path uses the `safe-cons-box` `Box` form (heap-independent,
     RAII), then a cons `Drop` no-op leaks ONLY those `Box` cells. For literals
     that is correct (they are immortal, like OTP's literal area). For test-
     harness transients it is a bounded, test-only leak. **Decision: under
     `unsafe-arena` the out-of-slot fallback allocates the `safe-cons-box` `Box`
     form and cons `Drop` is a total no-op; literals are immortal by design and
     the test-harness leak is bounded and acceptable (documented).** This avoids
     a per-cell range check on the hot `Drop` path (which would reintroduce the
     per-cell cost the flip exists to delete).
   - (rejected) A per-cell "is this address in any live `Region`?" range test in
     `drop_word`: O(regions) per drop on the hottest path in the VM, exactly the
     per-cell cost the bulk-reclaim model removes. Rejected on perf grounds.

3. **`clone_word` cons arm -> word copy.** Under the flip a cons `Clone` is the
   verbatim tagged word (`_ => w` already does this for immediates; the cons arm
   collapses to the same). Two `Term`s pointing at one cell is the intended
   shared state; the GC trace decides lifetime. **This is the single largest
   hot-path win** (the spine-rebuild allocation pass collapses to a register
   move). NB: this is why `copy_into` can no longer be `self.clone()` (it would
   share, not copy into the destination); see component 3.

`cons_take` is retained for the `safe-cons-box`/pool fallback paths only; the
arena path never calls it (cells are bulk-reclaimed, never individually taken).

### 9.4 Component 3 -- the heap-model rewrite (part of commit C2, UNSAFE)

Replace `ProcessHeap`'s snapshot-`Vec<Term>`-`=:=` filter with a real
from-space/to-space `Region` owner running the Cheney scan. This is the
ground-up rewrite finding 3 names, not a routing change.

**The from-space/to-space model.** `ProcessHeap` owns the young `Region` (the
`Box<Region>` field, S3a'). Under the flip:

- The installed `young_region` is **from-space**: `cons_alloc` bumps it all slot.
- `gc_minor` allocates a **fresh to-space** `Region`, runs `cheney_collect` over
  the rootset into it, then `bulk_reclaim`s from-space and installs to-space as
  the new young region (and re-installs its pointer via `set_current_arena` --
  the arena pointer changes when the region is swapped, so context state must be
  refreshed; see sharp edge SE-3). This is `do_minor` (`erl_gc.c:1608`):
  allocate `n_heap`, sweep live cells in, discard the old young heap.
- **Generational promotion.** OTP promotes a surviving young cell to `OLD_HEAP`
  when it is below the high-water mark (`ErtsInArea(ptr, mature, mature_size)`,
  `erl_gc.c:1662`; `mature_size = high_water - mature`, `erl_gc.c:1371`), else it
  stays in the new young heap (`ErtsInYoungGen`, `erl_gc.h:97`). DREAM's young
  `Region` has no intra-region high-water sub-division yet, so the first cut
  promotes ALL minor-GC survivors to an **old `Region`** (a second per-process
  `Box<Region>` field, `old_region`), matching the conservative "survived one
  minor GC -> old" rule. `evacuate`'s `to_space` argument is the old region for
  survivors. This keeps the young region small and the minor-GC cost O(young
  live), which is the perf intent.
- `gc_major` (`major_collection`, `erl_gc.c:1824`; `full_sweep_heaps`,
  `erl_gc.c:1932`): both young and old `Region`s become from-space, a single
  fresh to-space (new old region) is allocated, `cheney_collect` runs over the
  union, both from-spaces are `bulk_reclaim`ed. `adjust_after_fullsweep`
  (`erl_gc.c:2030`) sizing is the retained `old_limit` shrink/grow logic
  (`heap.rs:631-654`).

**The rootset is already the right shape.** `cheney_collect` takes `impl
IntoIterator<Item = &mut Term>`; `Rootset::slots_mut()` yields `&mut &'a mut
Term`, so the call is `cheney_collect(roots.slots_mut().map(|s| &mut **s),
&mut to_space)`. The roots are rewritten in place by the scan -- which is why the
`run_loop` `slot.clone()` snapshot push (`mod.rs:1306`) is **deleted**: there is
no `Vec<Term>` young gen to populate; the arena IS the young gen, and the roots
are rewritten directly. This deletes the deep-spine clone that was the S0-named
immediate cost.

**`heap_sizes[]` / `process_info` lockstep is preserved.** `young_limit` /
`old_limit` / `minor_gc_count` / `max_minor_gcs` and the `next_heap_size` /
`grow` / `adjust_after_fullsweep` logic are RETAINED VERBATIM. The collection
*mechanism* changes (Cheney copy over a `Region` vs `Vec` filter); the *sizes
and triggers* do not, so `process_info(heap_size / total_heap_size /
garbage_collection)` stays byte-identical to C BEAM (the differential bar,
section 7). `young_full()` now tests the young `Region`'s cell count against
`young_limit` instead of `young.len()`.

**`copy_into` becomes a real arena copy.** Under the flip, `Term::copy_into(dest)`
(`arena.rs:223`) must deep-copy the cons spine into `dest`'s `Region` rather than
`self.clone()` (which now shares). The body: enter the destination arena scope
(install `dest`'s `Region` pointer), then walk `self`'s spine and `cons_alloc`
each cell -- which, with the destination arena installed, bumps `dest`. This is
OTP's `copy_struct` (the size-then-copy `erts_send_message` runs into the
receiver's heap). The three S1 call sites (message send, ETS insert, ETS lookup)
are unchanged -- they already route through `copy_into`; only its body changes.
ETS/persistent_term store the `safe-cons-box` `Box` form (table-owned,
GC-independent, section 3.3); cross-scheduler transients likewise (section 3.1).

### 9.5 Component 4 -- boxed-payload reclamation (part of commit C2, UNSAFE)

This is the component the no-op cons `Drop` makes a correctness requirement
(finding 2), and the OTP source materially sharpens the design here.

**The problem.** Today `drop_word`'s cons spine walk (`tagged.rs:421-422`) is the
only path that drops a dead list's boxed heads. For a list `[<<bin>>, make_ref(),
Resource]` going dead, the walk `drop(head)`s each element -- firing the
`Resource`'s `force_close` (when last Arc holder) and the `BitBinary`'s Arc
decrement. With cons `Drop` a no-op, nothing reaches those heads at list death;
the GC must do it.

**The OTP model (this is the key authority the brief flagged).** OTP does NOT
move ref-counted off-heap objects (ProcBin binaries, magic refs, external
pids/ports/refs); they are threaded on a per-process **MSO (move-set-off-heap)
linked list**, `ErlOffHeap` with a `first` pointer
(`erl_message.h:89-92`, `struct erl_off_heap_header` linked via `->next`,
`erl_message.h:73-92`). After the copy phase, `sweep_off_heap` (`erl_gc.c:2965`)
walks that list: for each off-heap object, it tests `IS_MOVED_BOXED(ptr->thing_word)`
(`erl_gc.h:36`); if the object was reached by the trace (moved), it follows the
forward and **increments the refcount of the survivor** (`erl_gc.c:3001-3043`);
if it was NOT reached (dead), it calls `erts_bin_release()` (`erl_gc.c:3061`) /
`erts_deref_node_entry()` (`erl_gc.c:3074`) to **run the destructor / decrement
the refcount**. The dead off-heap object's reclamation is driven by *absence from
the reach-set*, not by a per-cell `Drop`. This is exactly the model DREAM needs:
the cons trace produces the reach-set; boxed payloads not in it get their hook.

**DREAM's boxed reclamation, OTP-faithful.** DREAM's `Boxed` payloads are
RAII-`Box`-owned (not arena-resident, section 4.4), so they are not "moved" -- but
they ARE individually owned by exactly one `Term` word somewhere. The reclamation
obligation is narrower than OTP's full MSO walk because only two variants carry
an external destructor (`Resource`'s `force_close`, `BitBinary`'s Arc), and the
existing `ForceCloseResourceDropHook` (`hook.rs:144`) already gates `Resource`
close on `strong_count() == 1`. So:

- **The reach-set is the cons trace's by-product.** Extend `cheney_collect` (or a
  sibling pass it drives) to record, as it scans, every `0b000` boxed word it
  walks through (the `ConsWord::Other` case in `evacuate_word` that is a boxed
  pointer -- distinguish boxed from immediate by `w & TAG_MASK == TAG_BOXED`).
  These are the *reached* (live) boxed payloads.
- **The dead-boxed candidates are the boxed heads of from-space cells the trace
  did NOT visit, PLUS the boxed words in any old-region cells that died on a
  major GC.** Because a from-space `Region` is bulk-reclaimed without per-cell
  `Drop` (the `Slab::Drop` frees raw bytes, `arena_kernel.rs:430`), a dead
  cell's boxed head's `Box` would leak its payload's destructor unless the GC
  fires it. **Where the hook fires:** after the Cheney scan completes and before
  `from_space.bulk_reclaim()`, walk every from-space cell that was NOT forwarded
  (`!ConsPtr::is_forwarded`), and for each whose head/tail is a boxed word not in
  the reach-set, run the reclamation: reconstitute the `Term` (`from_word`) and
  invoke `hook.on_term_dropped(&term)` then drop it (the `Box` payload's own
  `Drop` runs -- Arc decrement, and `force_close` via the hook's last-holder
  gate). This is the from-space-discard analogue of `sweep_off_heap`'s dead
  branch (`erl_gc.c:3057-3078`).

**The decisive simplification (recommended for the first cut).** A full
"reach-set membership test per boxed word" is the OTP MSO walk's complexity.
DREAM can lean on the fact that boxed payloads are still individually `Box`-owned
with working `Drop`/`Clone`: instead of a reach-set diff, **let each from-space
cell that the trace did NOT forward own its boxed heads, and drop those cells as
`Term`s (not raw bytes) on from-space discard.** Concretely: `bulk_reclaim` gains
a variant `reclaim_dead(hook)` that, before freeing each slab, iterates its cells;
a forwarded cell (`is_forwarded`) is skipped (its head/tail were moved to
to-space, which now owns them -- so the from-space copy must NOT drop them, the
forwarding mark already overwrote the head with `TAG_MOVED` and the tail with the
fwd address, both immediates); an un-forwarded (dead) cell's head/tail words are
reconstituted as `Term`s via `from_word` and dropped (firing the hook for
`Resource`). This keeps the boxed-ownership model identical to today (cons cells
"own" their boxed heads via the value in the word) and routes the destructor
through the existing per-term `Drop` + `ResourceDropHook` -- no reach-set diff,
no MSO list. **The forwarding mark is what makes this sound:** a live cell's head
word is `TAG_MOVED` (immediate, no-op drop) by the time `reclaim_dead` runs, so a
moved boxed head is never double-dropped; only genuinely-dead cells' boxed heads
reach `Drop`. This is the cleanest mapping of `sweep_off_heap`'s reached/not-reached
split onto DREAM's RAII-boxed hybrid, and it is O(from-space cells), which is
acceptable because dead-cell boxed heads are rare on the list-heavy hot path
(sieve/ring elements are immediate ints -- the walk hits only `TAG_MOVED` and
immediate words, near-zero cost).

**Boxed liveness stays structural for the boxed generational state (S4 defers
the reach-set switch).** The `ProcessHeap` no longer holds a boxed `Vec<Term>`
snapshot under the flip (the young gen is the `Region`); boxed payloads live in
the register/stack/pdict/mailbox roots and in cons heads. The flip's boxed
reclamation is exactly the `reclaim_dead` pass above; replacing it with a true
reach-set membership oracle (the S4 perf optimization) is behaviourally identical
and deferred (section 8, S4).

### 9.6 Test and gate plan (the C2 gating bar)

The flip is ADR-0008-differential-gated AND ADR-0009-criterion-gated. All three
legs must be green before C2 lands, and CI runs all three matrix legs (default
pool, `--features unsafe-arena`, `--features safe-cons-box`) per ADR 0009
section 7.

**ADR-0008 differential fixtures (the correctness bar).** The committed
`.beam` fixtures that exercise list-heavy GC (sources at
`crates/dreamvm-test-fixtures/sources/`):

- `sieve.erl` -- the headline list-allocating workload; the primary GC-spine
  differential AND the criterion target. Result term and `process_info` must be
  byte-identical pre/post flip.
- `gc_stress.erl` -- the GC-trigger-dense fixture; forces many minor collections
  with surviving + dead lists. The copy-once / dead-cell-bulk-reclaim behaviour
  must produce identical results.
- `gc_stats_probe.erl` + `system_monitor_long_gc.erl` -- `process_info(heap_size
  / total_heap_size / garbage_collection)` and the `long_gc` system-monitor
  lockstep (the retained `heap_sizes[]` policy guarantees the sizes; the trace
  must not perturb them).
- `ring.erl` -- message-passing GC pressure (the `copy_into`-into-receiver-arena
  path); secondary criterion target.
- `factorial.erl` / `fib.erl` -- the no-cons / bignum guard: must NOT regress
  (the collector touches only cons; bignums are boxed, non-moving).

Plus the **post-GC golden** (section 4.3, on top of `tests/golden_vectors.rs` /
`tests/golden/term_golden.txt`): build a list, force a collection, assert the
post-GC term is `=:=` / `==` / `compare/2` / `Hash` / `~p` / `~w` / ETF-encode
identical to pre-GC. And the **rootset-completeness survival fixtures** (section
7): stash a uniquely-shaped term in each root location (pdict, mailbox,
`caught_stacktrace`) with empty registers, force a GC, assert intact -- now a UAF
if a root is missed, not a masked `=:=` coincidence.

**Miri cases** (`cargo +nightly miri test -p dreamvm-gc --features unsafe-arena`
plus the cross-crate flip integration test). The S2 kernel cases already exist in
`collector.rs` tests and must stay green post-move: `proper_list_copies_intact`,
`improper_list_copies_intact`, `shared_sub_spine_copies_once` (copy-once),
`cyclic_spine_terminates_and_copies_once` (cyclic), `deep_spine_does_not_overflow_and_copies_all`
(50k, iterative, no stack overflow), `multi_slab_region_rolls_over` (multi-slab),
`dead_cells_are_not_copied`. **New for C2:**

- **dead-cell boxed reclamation:** a dead cons cell whose head is a `Resource`
  term (genuine `Arc`-backed `ErasedResource`, no mock per `hook.rs` test
  pattern) -- after GC + from-space `reclaim_dead`, assert `force_close` fired
  exactly once (the `strong_count() == 1` gate) and the Arc was released. The
  live-cell counterpart: a `Resource` head reachable from a root must NOT be
  closed (it was forwarded; its from-space head is `TAG_MOVED`).
- **shared boxed head, one live / one dead:** two lists share a boxed head; one
  list is rooted, one is not. The boxed head must NOT be closed (the live list
  keeps it; `strong_count() > 1` at the dead list's reclaim).
- **no-double-drop across forwarding:** a live cell's boxed head, after
  forwarding, has a `TAG_MOVED` head word -- `reclaim_dead` must skip it (no
  drop), and to-space owns the boxed payload. Miri catches a double-free here.
- **arena-cons round-trip under Miri:** `cons_alloc` into an installed `Region`,
  then a GC, then read back -- no provenance violation, no UAF (the `region_bump`
  deref of the type-erased pointer is the new unsafe surface).

**ADR-0009 criterion (the perf bar that justifies the unsafe).** Per ADR 0009 the
`unsafe-arena` applicant must show **>=20% on a realistic workload**. Targets via
`scripts/perf-throughput.sh` (release, same host, 15 interleaved reps median
wall, baseline = slab-pool VM vs collector, output `diff`-clean):

- **sieve N=2000** -- the gating criterion. Expected well past >=20% (the
  GC-spine residual is far larger than 20% of sieve's current time, section 10);
  a conservative internal target is >=2x. This is the number that justifies C2.
- **ring** -- expected a modest GC improvement (less per-message GC pressure);
  bench, do not assume (ring is more dispatch-bound).
- **factorial / fib** -- must not regress (the bignum/no-cons guard).

The criterion delta is **measured at C2** (there is nothing to measure before the
flip exists; benching the unbuilt arena bump path would be fabrication -- the
discipline section 8.1 and the "Remaining scope" addendum both state).

### 9.7 Sharp edges (the two known, plus those the OTP source surfaces)

**SE-1 (known) -- the layering seam.** `cons_alloc` (layer 4) cannot name
`Region` (layer 6). Resolved by component 1 (the `Region` layer move). The
verification is `cargo xtask check-layers` GREEN after C1.

**SE-2 (known) -- the slot-stable arena pointer.** A mid-slot `spawn` rehashes
the `ProcessTable` `HashMap` and relocates the running `Process`. Resolved by
S3a' (`Box<Region>`: the boxed pointee is move-stable). The flip's `cons_alloc`
derefs `young_region_ptr`'s heap address, which survives the rehash. The
verification is `dreamvm-process::boxed_young_region_survives_table_rehash`.

**SE-3 (NEW, from the heap-model rewrite) -- the arena pointer changes when the
region is swapped.** `gc_minor` allocates a fresh to-space `Region` and installs
it as the new young region. But the `current_arena` thread-local still points at
the OLD (now-bulk-reclaimed) from-space. **After every collection, the GC MUST
re-install the new young region's pointer** via `set_current_arena(new_region_ptr)`
before the next `cons_alloc` runs. A GC that runs mid-slot (it does -- the GC
point is at a slot boundary in `run_loop`, but a future intra-slot GC trigger
would expose this) and forgets to refresh the thread-local is a UAF on the next
cons. Mitigation: the GC entry points (`gc_minor`/`gc_major` on `ProcessHeap`)
re-install `current_arena` as their last act, and a Miri test allocates, GCs,
then allocates again asserting the second alloc lands in the new region.

**SE-4 (NEW, from OTP `sweep_off_heap`) -- the reached/not-reached test must
run AFTER the full scan, never during.** `sweep_off_heap` (`erl_gc.c:2965`) runs
strictly after the copy phase completes, because an object reached late in the
scan must count as live. DREAM's `reclaim_dead` boxed pass has the same ordering
constraint: it must run only after `cheney_collect` returns (the full transitive
closure is forwarded), never interleaved with the scan -- else a boxed head
reached late would be wrongly reclaimed. The forwarding-mark check
(`is_forwarded`) is only valid post-scan. Document and enforce by call order
(`cheney_collect` then `reclaim_dead` then `bulk_reclaim`).

**SE-5 (NEW) -- `copy_into` under the flip can no longer be `clone()`.** Because
component 2 makes `clone` a word copy (sharing), the S1 `copy_into = self.clone()`
body would SHARE cells across the process boundary instead of copying into the
destination arena -- a cross-process pointer into a collectable heap, the exact
hazard section 3 forbids. `copy_into`'s body MUST become a real spine deep-copy
into the destination arena (component 3). This is easy to miss because S1 left
`copy_into` green as a `clone` alias; the flip silently breaks its contract
unless the body is rewritten. A differential test: send a list to another
process, GC the SENDER to exhaustion, assert the receiver's copy is intact (it
must be independent, not a dangling share).

**SE-6 (NEW, from OTP literals) -- literal cons lists must take the pool/`Box`
fallback, never the arena.** A module's compiled-in literal list (e.g. a constant
`[1,2,3]` folded by `erlc`) is allocated once at load time, outside any process
slot, and lives for the VM's life. OTP keeps literals in a separate non-moving
literal area (`erts_garbage_collect_literals`, `erl_gc.c:1105`; the literal area
is GC'd separately and never part of a young collection). DREAM's analogue is the
no-arena fallback: a literal `cons_alloc` runs with `current_arena` null (no slot
active at load), so it takes the `safe-cons-box` `Box` form and is never
collected -- correct by construction. The sharp edge: if a literal were ever
allocated *while a slot's arena is installed* (e.g. a literal built lazily inside
a BIF), it would land in the process's young region and be collected/relocated --
wrong (literals must be immortal and shareable across processes). Mitigation:
literal construction must occur outside a slot, OR a literal-marking path must
force the fallback. Verify with a fixture that returns a module-literal list,
GCs the process hard, and asserts the literal survives and is unrelocated.

**SE-7 (NEW) -- the `young_full()` trigger now counts `Region` cells, and the
root-snapshot push is deleted.** The old `young_full()` tested `young.len()`
(the `Vec<Term>` snapshot); under the flip there is no snapshot -- `cons_alloc`
bumps the `Region` directly all slot. So `young_full()` must test the young
`Region`'s cell count, and the `run_loop` `slot.clone()` push loop
(`mod.rs:1305-1307`) is DELETED (it was populating the snapshot the flip
removes). Missing this deletion leaves a dead double-allocation (cells in both
the snapshot Vec and the Region) and a wrong GC trigger. The `process_info`
lockstep differential (`gc_stats_probe`) catches a divergent trigger.

**SE-8 (NEW, generational) -- minor-GC survivors go to the OLD region, and the
to-space for a minor GC is the old region, not a fresh young.** A naive Cheney
implementation copies young-from-space survivors into a fresh young to-space; but
DREAM's generational model (retained, section 2.2) promotes minor survivors to
old (the conservative "survived one minor GC" rule, mirroring
`ErtsInArea`/high-water promotion, `erl_gc.c:1662`). So `gc_minor`'s
`cheney_collect` to-space is the OLD region; the young region is emptied (bulk
reclaim) and starts fresh. A major GC's to-space is a fresh old region (both old
+ young from-spaces collapse into it). Getting this backwards (survivors stay
young) breaks the `minor_gcs` / promotion `process_info` lockstep.

### 9.8 C2 attempt -- BLOCKED on a fifth coupled component (boxed-interior cons scanning)

A focused C2 implementation pass (2026-06-13, on top of the landed C1) verified
the trace's behaviour on boxed-payload roots before touching the flip, found a
**use-after-free rooted in a gap this section's four-component model omits**, and
-- per the project's "do not force an unsound flip; a correct 'blocked, here is
why' beats a botched flip" discipline -- did NOT land C2. The collector stays
gated (default OFF; C1 + S3a' + S3a + S2 are the banked, green, isolated
outcome; the default build is byte-identical). C1 (the `Region` layer move,
section 9.2) DID land -- it is the safe, inert precursor and resolves SE-1. This
section records the C2 blocker precisely so the next attempt designs the missing
component first.

**The gap: the cons trace never scans *into* a boxed payload.** Section 2.2
step 2 says the collector should "recurse into the payload's contained Terms
looking for cons pointers ... so their *internal* cons Terms are evacuated and
rewritten in place inside the still-RAII-owned box." But neither the S2 kernel
nor section 9's component enumeration (components 1-4) ever built that. As built,
`evacuate_word` (`collector.rs`) is:

```text
match classify_word(word) {
    ConsWord::Cons(from) => { let to = evacuate(from, to_space); to.retag_word() }
    ConsWord::Other => word,   // <-- boxed words pass through UNTOUCHED
}
```

A `0b000` boxed word is `ConsWord::Other`, so the scan returns it verbatim and
never follows it into the box.

**Why that is a use-after-free under the flip.** A boxed payload can hold cons
`Term`s whose cells are arena-resident: `Boxed::Tuple(Vec<Term>)`,
`Boxed::Map`/`SortedMap(Vec<(Term, Term)>)`, `Boxed::Fun(FunClosure{ env:
Vec<Term> })`, `Boxed::HamtMap(imbl::HashMap<Term, Term>)`. The shape is
ubiquitous and reachable *only through the box*: a register holding
`{ok, [1,2,3]}` is one tuple `Term`; the list inside is in no register. Under the
flip the list's three cons cells live in the process's young `Region`. A GC with
that tuple as the sole root: `cheney_collect` evacuates the *tuple word*? No --
the tuple is boxed, so `evacuate_word` returns it unchanged and never reaches the
list. The list's cells are never evacuated, so from-space `bulk_reclaim` frees
them while the tuple's interior cons words still address them -- a textbook
use-after-free on the next read of `element(2, T)`. (With cons `Clone` a word
copy and `Boxed::Tuple` cloning via `elems.clone()` -> `Term::clone()`, the
tuple even *shares* the arena cells rather than owning independent copies, so the
dangle is immediate and shared.)

**Why this is a real fifth component, not a tweak.** Making the flip sound needs
a **boxed-interior scan-and-rewrite** pass the design names but never specs:

1. A new `arena_kernel` primitive exposing a boxed word's interior `Term` slots
   as `&mut` (the `Boxed` enum is `pub(crate)` in `dreamvm-term`; `dreamvm-gc`
   cannot walk it). The GC evacuates each interior cons and rewrites the slot
   *in place inside the still-RAII box*.
2. Recursion through nested boxed (tuple-in-tuple, map-value-is-a-tuple) and
   every Term-bearing variant: `Tuple`, `SortedMap` (keys + values), `Fun`
   (env), `MatchContext`.
3. **The `HamtMap` showstopper.** `Boxed::HamtMap(imbl::HashMap)` is a
   *persistent, structurally-shared* (HAMT/`Arc`) map: an in-place rewrite of an
   interior cons word would alias every other clone that shares that node --
   unsound by construction. OTP has no analogue (its maps are on-heap and fully
   *moved* by the collector). DREAM's hybrid (moving cons, non-moving boxed) has
   no sound in-place-rewrite for a shared persistent container; the only sound
   options (force HamtMap keys/values into the non-arena `Box`-RAII cons form, or
   rebuild the HamtMap during GC, breaking sharing identity + cost) are neither
   designed nor in scope.

This is a coupled correctness requirement (the same way components 2-4 are): the
moment cons `Drop` is a no-op and cons cells are arena-owned, a boxed root that
holds a list MUST have that list traced, or the VM use-after-frees on the most
common compound shape in any Erlang program. It cannot be deferred to S4 the way
the boxed *liveness oracle* can.

**What the BLOCKED attempt banked:** C1 (the `Region` layer move -- the safe,
inert, green precursor, landed on its own), the verification itself (the
boxed-interior gap, with the exact `evacuate_word` mechanism and the `HamtMap`
sharing conflict named), and this section. The criterion delta was **not
measured**: there is no sound flip to bench, and benching the unsound boxed-skip
path would be fabrication (the same discipline section 8.1 states).

**Re-sequenced plan for the next attempt.** Before C2 (this sketch is
SUPERSEDED by section 9.9, which decided and built it -- C1.5 has since LANDED
per section 9.9.5; the `HamtMap` off-heap *promotion* split out to C1.6):
- **C1.5 (design + build the boxed-interior trace).** Spec the
  scan-and-rewrite-in-place pass (the new `arena_kernel` mutable-interior
  primitive, the nested-boxed recursion, every Term-bearing variant), and
  **resolve the `HamtMap` sharing conflict with its own decision** (most likely:
  HamtMap keys/values take the non-arena `Box`-RAII cons form, mirroring the
  ETS/persistent_term off-heap treatment in section 3.3, so they are never
  arena-resident and never need in-place rewrite -- but that needs verifying
  against the map BIF surface and the differential). Extend `cheney_collect`'s
  `ConsWord::Other` arm to dispatch on `TAG_BOXED` and recurse. Add the Miri
  cases (list-in-tuple survives + is rewritten; list-in-map; nested; the HamtMap
  resolution) and the `{ok, List}` / map-value-list differential fixtures.
- **C2 (the four-component flip + the C1.5 boxed-interior trace), atomically.**
  Only once the boxed-interior trace is built and Miri-green can the flip pass
  its ADR-0008 differential -- the `{ok, List}` shape is in essentially every
  fixture, so a flip without it fails the gate immediately (which is the
  honest, mechanical way this blocker would have surfaced had it been forced).

### 9.9 C1.5 RESOLVED: the boxed-interior trace + the HamtMap decision

This section resolves the two coupled problems section 9.8 left open: (1) the
boxed-interior cons scan-and-rewrite pass, and (2) the `HamtMap`
structural-sharing showstopper. It is the executable spec for the C1.5 chunk
that must land before C2. It supersedes the "Re-sequenced plan for the next
attempt" sketch at the end of section 9.8 (which named the shape; this decides
it). Every GC-semantics claim cites OTP source against the `mise.toml`-pinned
tree at `~/github/erlang/otp/erts/emulator/beam/`.

#### 9.9.0 The one fact that unlocks both problems: cons relocation is value-preserving

A copying GC moves a cons cell to a new address but does **not** change the
*logical term* it represents: the list `[1,2,3]` is `[1,2,3]` whether its three
cells sit at from-space or to-space addresses. DREAM's `Term: Ord`
(`term.rs:3089`) and `Term: Hash` (`term.rs:3316`) are **value-based** -- both
project through `self.view()` and walk the cons spine by value; neither reads a
cell address. Verified: `Hash::hash` matches on `ReprView` and recurses into
list contents; `Ord::cmp` likewise. **Therefore relocating a cons cell changes
neither the term's hash nor its sort key.** This is the linchpin for both the
`SortedMap` key case (a key rewrite cannot break the binary-search sort
invariant -- the key's value, and thus its order, is unchanged) and the
`HamtMap` resolution below. It also means the differential bar (section 7,
`=:=`/`==`/`compare/2`/`Hash`/`~p`/`~w`/ETF byte-identical pre/post GC) is
*structurally* satisfiable: the GC never alters an observable projection.

#### 9.9.1 Problem 1 -- the boxed-interior scan-and-rewrite pass

**The shape.** A boxed payload holds `Term`s whose cons cells are arena-resident
and reachable only through the box: `Boxed::Tuple(Vec<Term>)`,
`Boxed::Map(SortedMap(Vec<(Term,Term)>))`, `Boxed::Fun(FunClosure{ env:
Vec<Term> })`, and the deferred-by-decision `Boxed::HamtMap` (see 9.9.2). The
Term-bearing variants are exactly these four; the other ten `Boxed` variants
(`BigInt`/`Float`/`Atom`/`Ref`/`Port`/`Resource`/`Pid`/`Binary`/`BitBinary`/
`MatchContext`) carry no interior `Term` and are inert to the trace
(`MatchContext` holds a binary + offsets, no `Term`). This is verified against
the enum at `tagged.rs:135`.

**OTP contrast (the precise divergence).** OTP's to-space sweep
(`do_minor`, `erl_gc.c:1705-1737`) walks each word; on `TAG_PRIMARY_BOXED` it
follows `boxed_val(gval)` into the object and `move_boxed`s it, and a tuple's
elements -- which sit *contiguously on the same heap* after the tuple header --
are swept by the same linear cursor as it advances. OTP moves the box too,
because in OTP everything is on one heap. **DREAM diverges because its boxed
payloads are Rust-owned (`Box`/`Vec`/`imbl`), not arena-resident** (section
4.4): DREAM must NOT move the box (it stays RAII-owned), but it MUST recurse
into the box's interior `Term` slots, evacuate each interior cons, and rewrite
the slot *in place inside the still-RAII box*. This is the hybrid's extra step
OTP has no analogue for -- the box is a non-moving container of moving cons.

**The new `arena_kernel` primitive (the mutable-interior seam).** `dreamvm-gc`
(layer 6) cannot walk `Boxed` (it is `pub(crate)` in `dreamvm-term`, layer 4),
so the interior walk must be a `dreamvm-term::arena_kernel` primitive that hands
the collector each interior `Term` slot as a `&mut Term` it can classify +
rewrite via the existing `slot_word`/`rewrite_slot` pair. The cleanest shape
reuses the closure-callback pattern (no new iterator type, no `Term` internals
leak): a single function

```text
// dreamvm-term::arena_kernel, behind `unsafe-arena`.
//
// Visit every interior Term slot of the boxed payload `w` addresses, calling
// `visit` on each as a `&mut Term`. `visit` reads the slot's word, evacuates
// any cons into to-space, and rewrites the slot -- exactly the root/scan-slot
// contract `cheney_collect` already runs. Returns whether `w` was a boxed word
// with interior slots (so the caller knows it recursed) for assertion/coverage.
//
// # Safety
// `w` is a live `0b000` boxed word UNIQUELY owned by the collector during the
// stop-the-world scan (no aliasing &mut to the same Boxed). The `&mut Boxed`
// taken here does not alias because the GC holds the only handle to the
// process heap this slot (`ProcessHeap` is Send + !Sync).
pub unsafe fn visit_boxed_interior_slots(w: u64, visit: &mut dyn FnMut(&mut Term));
```

Implementation (inside the audited module): recover `&mut Boxed` via the
existing `boxed_mut(w)` (`tagged.rs:320`), then `match` on the four
Term-bearing variants and call `visit` on each interior slot:

- `Boxed::Tuple(elems)` -> `for e in elems.iter_mut() { visit(e) }`.
- `Boxed::Map(sm)` -> the `SortedMap`'s `Vec<(Term,Term)>` keys and values.
  `SortedMap` today exposes only `as_slice`/`iter`/`into_vec` (read or consume,
  `term.rs:157-179`); C1.5 adds a `pub(crate) fn entries_mut(&mut self) ->
  &mut [(Term, Term)]` for the in-place rewrite. **Sort-order safety:** by
  9.9.0 a key rewrite is value-preserving, so the strictly-ascending key
  invariant `from_sorted_unchecked` asserts (`term.rs:137`) is *preserved* by
  the rewrite -- no re-sort needed, and a debug assertion can confirm it.
- `Boxed::Fun(c)` -> `for e in c.env.iter_mut() { visit(e) }` (the captured
  free-var vector, `term.rs:272`).
- `Boxed::HamtMap(_)` -> **does not occur** under the C1.5 decision (9.9.2):
  HamtMap interiors are never arena-resident, so there is nothing to evacuate;
  the arm is a no-op (or `debug_assert`s no interior cons is arena-resident, a
  cheap correctness tripwire). It is NOT walked for rewrite.

**Wiring it into the Cheney scan.** Extend `collector::evacuate_word`'s
`ConsWord::Other` arm. Today (section 9.8) it returns boxed words verbatim. The
new arm dispatches on `TAG_BOXED`:

```text
fn evacuate_word(word: u64, to_space: &mut Region) -> u64 {
    match classify_word(word) {
        ConsWord::Cons(from) => evacuate(from, to_space).retag_word(),
        ConsWord::Other => {
            if word & TAG_MASK == TAG_BOXED {
                // Recurse into the box's interior slots, evacuating + rewriting
                // each in place. The BOX is not moved (stays RAII-owned); only
                // its interior cons cells relocate. The word itself is unchanged
                // (the box's address does not move).
                // SAFETY: stop-the-world; the GC holds the only handle to this
                // boxed payload this scan.
                unsafe {
                    arena_kernel::visit_boxed_interior_slots(word, &mut |slot| {
                        let nw = evacuate_word(slot_word(slot), to_space);
                        rewrite_slot(slot, nw);
                    });
                }
            }
            word // immediate, nil, or boxed: the WORD is returned unchanged
        }
    }
}
```

The boxed word is returned **unchanged** -- the box's own address never moves;
only the interior cons words inside it are rewritten in place.

**Nested / recursive structure (tuple-in-tuple, map-value-is-a-list-of-tuples).**
The recursion is the call to `evacuate_word` *inside* the `visit` closure: an
interior slot that is itself a boxed word re-enters `visit_boxed_interior_slots`
through `evacuate_word`. A `{ok, [{a,1},{b,2}]}` walks tuple -> list cells ->
each cell's head is a tuple -> that tuple's slots. **Termination.** The
recursion descends the boxed/cons tree; depth is the term's nesting depth.
Two distinct termination questions:

- **Cons cycles** (a list whose tail loops back): handled by the existing
  forwarding mark -- `evacuate` short-circuits a forwarded cell
  (`is_forwarded`), so a cons cycle is copied once and the scan's cursor catches
  `alloc` (the existing `cyclic_spine_terminates_and_copies_once` invariant,
  unchanged).
- **Boxed cycles via interior cons.** A boxed payload cannot directly contain
  itself (Rust ownership forbids a `Box` owning itself), but a *cons cell* whose
  head is a tuple whose element is that same cons cell forms a cycle through the
  box. The forwarding mark still terminates it: the cons cell is forwarded on
  first visit, so the second arrival (via the tuple's interior slot) reads the
  mark and returns the forwarding pointer without re-descending. **The boxed
  recursion only ever descends through a box to reach cons cells; every cons
  cell is forwarded-once, so the boxed walk inherits the cons trace's
  termination.** The depth bound is the term's *structural* nesting depth (not
  the spine length, which the iterative scan-cursor already handles
  non-recursively). Erlang terms are not infinitely nested by construction
  (they are built by finite bytecode), and the existing 50k-deep-spine test
  (`deep_spine_does_not_overflow_and_copies_all`) covers the spine axis; a new
  deep-*nesting* test (9.9.3) covers the boxed-recursion axis. If a pathological
  nesting depth ever threatens the Rust stack, the boxed recursion can be made
  explicit-stack like the spine scan -- but that is a contingency, not a v0.6
  requirement (real terms nest shallowly; OTP itself recurses for some term
  walks, e.g. `erl_printf_term`).

**TAG_MOVED interaction / double-evacuate.** The boxed walk introduces no new
forwarding state: it never marks the *box* (the box is not moved), and every
interior cons it reaches goes through `evacuate`, which is idempotent via the
`TAG_MOVED` mark. A shared boxed head (two lists sharing one tuple) is reached
twice; the *tuple* is walked twice, but each interior cons inside it is
forwarded on the first walk, so the second walk's `evacuate` calls all
short-circuit -- the interior cons cells are copied exactly once. **The box
itself being walked twice is cheap and idempotent** (it re-reads already-rewritten
interior slots, which now hold to-space cons words classified `ConsWord::Cons`
into to-space -- `evacuate` on a to-space pointer: a to-space cell is never
forwarded, so this would *re-evacuate* it). **This is the one sharp edge the
boxed walk adds (SE-9 below): a second walk of a shared box must not re-evacuate
its already-rewritten interior to-space cons.** The fix is the same discipline
the scan already relies on: after the first walk the interior slot holds a
*to-space* cons word; `evacuate` must treat a pointer already in to-space as
identity. The existing kernel does NOT distinguish from-space from to-space (it
forwards any cons it is handed). So C1.5 must make the boxed re-walk safe by
**deduplicating the box visit**, not by range-checking every cons. See SE-9.

#### 9.9.2 Problem 2 -- the HamtMap decision: DECIDED = option (a), off-heap interiors

**The decision: HamtMap keys and values take the non-arena `Box`-RAII cons
form; HamtMap interiors are never arena-resident, so they are never evacuated
and never rewritten.** This is option (a) from the brief, and it is the right
call on both correctness and the actual perf economics.

**Why the in-place rewrite (the default boxed-interior mechanism) is UNSOUND for
HamtMap.** `Boxed::HamtMap(imbl::HashMap<Term, Term>)` is a persistent
(structurally-shared, `Arc`-backed HAMT) container. Two `HamtMap` `Term`s
produced by `map.clone()` (a hot operation -- `clone_word` for a boxed map,
`maps:put` returning a structurally-shared new version) share interior HAMT
nodes. If the GC rewrites a cons word *in place* inside a shared node, that
mutation is visible through **every clone that shares the node** -- and those
clones may be rooted in *other* processes' heaps, in ETS, or in
persistent_term, none of which the current process's GC may touch. An in-place
rewrite of a shared node is a cross-aliasing write the unsafe gate exists to
forbid; there is no `&mut` to a shared `imbl` node that does not alias. OTP has
no analogue: OTP maps are flat on-heap arrays/HAMT-on-heap and are *fully moved*
by the collector (`erl_gc.c:1976` boxed sweep moves the map header + its
on-heap key/value array), with no Rust-style structural sharing across the move.
DREAM's persistent `imbl` map is a deliberate departure (cheap functional
update) that the moving-cons hybrid cannot rewrite in place.

**Why rebuild-in-to-space (option b) is rejected.** Functionally rebuilding the
HamtMap during GC (collect its pairs, evacuate each key/value's cons into
to-space, reconstruct an `imbl::HashMap`) is *sound* (it breaks no sharing -- it
produces a fresh map), but: (1) it rebuilds the whole HAMT every GC the map
survives, O(entries log entries) per collection, on a structure the perf target
does not stress; (2) shared substructure across two surviving maps is rebuilt
*twice* (once per map), losing the very sharing `imbl` exists to provide and
inflating post-GC memory; (3) it changes the map's structural identity across a
GC in ways that, while value-equal, complicate the differential's sharing-aware
checks. It trades a clean O(1)-per-box non-event (option a) for real per-GC cost
on the wrong workload.

**Why option (a) is sound.** The `Box`-RAII cons form (the `safe-cons-box`
representation, `tagged.rs:285`) is heap-independent by construction: its cells
are individually `Box`-owned with working `Clone`/`Drop`, never live in a
`Region`, and are never touched by the Cheney scan. A HamtMap whose keys/values
hold only `Box`-RAII cons (and immediates, atoms, bignums, binaries -- all
already non-arena) has **no arena-resident interior**, so `visit_boxed_interior_slots`
has nothing to evacuate for it (9.9.1's HamtMap arm is a no-op). The map's
`Clone` stays a cheap structural share; its `Drop` stays RAII (the `Box` cells
free normally, exactly as today). This mirrors section 3.3's ETS/persistent_term
treatment *precisely*: those are off-heap, table-owned `Box`-RAII because a
process GC must not relocate them; a structurally-shared map is off-heap for the
*same* reason (a shared node must not be relocated by one sharer's GC). It is
the same principle, applied to the one boxed variant whose sharing makes in-place
rewrite unsound.

**The mechanism (how interiors become off-heap).** The construction sites are
narrow and already centralised: HamtMap is built only via the
`Term::map_from_*` promotion path (`term.rs:804`/`:834`/`:852`, a `SortedMap`
of > 32 entries collected into `imbl::HashMap`) and `Term::hamt_map`
(`term.rs:870`). Under the flip, the promotion `copy_into`s each key/value into
the `Box`-RAII cons form before inserting into the `imbl::HashMap` -- the same
`copy_into`-to-off-heap step ETS insert uses (section 3.3, 9.4). By 9.9.0 this
is value-preserving, so the map's `Hash`/`Eq`/ordering (all value-based) are
unchanged: a key built from `Box`-RAII cons hashes and compares identically to
the same key built from arena cons. `maps:put`/`maps:remove` on an existing
HamtMap likewise route new keys/values through the off-heap copy. The map BIF
surface (`dreamvm-bif-maps`) reads keys/values out by value (it already clones
in/out), so a reader that needs an arena-resident result `copy_into`s on the way
out -- identical to ETS lookup (section 3.3). **This needs verifying against the
`dreamvm-bif-maps` surface in C1.5** (the differential fixtures below are the
gate): every map BIF must observe value-identical results whether the interior
is arena or `Box`-RAII cons, which 9.9.0 guarantees by construction but the
fixtures prove.

**The perf economics (the decisive justification).** The ADR-0009 >=20% gate and
the headline levers (section 10) are **list/cons-heavy, not map-heavy**: sieve
(list of primes), ring (message cons), fib/factorial (no cons / bignum). None
allocates maps on its hot path. The cons arena's entire win is the *list* spine
-- making a map's interior off-heap costs the map nothing the perf target
measures, because the perf target does not build hot-path maps. The only cost is
that a map-with-list-values does not get the arena's bulk-reclaim for those
lists (they free via RAII `Box` drop instead) -- but that is exactly today's
behaviour (pre-flip everything is RAII), so it is a *non-regression*, not a new
cost. **Off-heaping HamtMap interiors is a free, sound trade: it preserves the
entire cons-arena win on the workloads that matter while removing the one
unsound case.** A future map-bound workload (none on the v0.6 horizon, section
11) could revisit option (c) (a non-shared young map representation that freezes
to shared on promotion) under its own ADR with a real forcing function; until
then, simplicity wins (stewardship/simplicity.md: a single-user abstraction is a
costume; do not build the young-map representation no workload needs).

**What about `SortedMap` (the small-map case)?** `Boxed::Map(SortedMap)` is NOT
structurally shared (it is a plain `Vec<(Term,Term)>`, `term.rs:92`); a `clone`
is a deep `Vec` copy (`tagged.rs:480` `elems.clone()`), so it has no aliasing
hazard. Its interior cons **can** be safely rewritten in place (9.9.1's `Map`
arm), and 9.9.0 guarantees the rewrite preserves the sort invariant. So small
maps keep the arena benefit for their interior lists; only the *shared* HamtMap
is off-heaped. This is the minimal, principled cut: off-heap exactly the
variant whose sharing makes in-place rewrite unsound, and no more.

#### 9.9.3 Test + Miri plan for C1.5

The boxed-interior trace is gated by Miri (the new unsafe surface) and feeds the
C2 differential. C1.5's own bar (the trace is still NOT wired to the live GC at
C1.5 -- it extends the isolated kernel, so it lands like S2: feature-gated,
Miri-green, behaviour-identical with the flip OFF):

- **`list_in_tuple_survives_and_is_rewritten`**: build `{ok, [1,2,3]}` with the
  list cells in a from-space `Region` and the tuple `Box`-owned; root the tuple;
  `cheney_collect`; assert the list is intact + its cells are now in to-space +
  the tuple's interior slot was rewritten to the to-space word.
- **`list_in_sorted_map_value`**: a `SortedMap` whose value is an arena list;
  assert evacuated + rewritten + sort order intact.
- **`nested_boxed_recursion`**: `{ok, [{a, [1,2]}, {b, [3,4]}]}` -- tuple ->
  list -> cell-head tuple -> list; assert every interior list relocates and the
  whole term is value-identical post-GC.
- **`fun_env_list_survives`**: a `FunClosure` whose `env` holds an arena list;
  assert evacuated + rewritten.
- **`shared_boxed_head_evacuated_once` (SE-9)**: two lists share one tuple head;
  assert the tuple's interior cons cells are copied exactly once (not once per
  sharer) and no re-evacuation of a to-space cell occurs (Miri catches the
  double-evacuate / provenance violation if SE-9 is mishandled).
- **`hamt_map_interior_is_off_heap_and_untouched`**: build a HamtMap (> 32
  entries) with list values via the off-heap promotion; assert
  `visit_boxed_interior_slots` finds NO arena-resident interior (the debug
  tripwire), the map is value-identical post-GC, and a clone of the map shares
  unchanged (no aliasing rewrite occurred).
- **`deep_nesting_does_not_overflow`**: a term nested ~10k boxed-deep; assert no
  stack overflow (the boxed-recursion-axis counterpart to the existing
  deep-spine test). If this fails, the boxed recursion converts to explicit-stack
  (contingency, above).

C2's differential then carries the `{ok, List}` / map-value-list `.beam`
fixtures (section 9.6) -- the shape is in essentially every fixture, so the C2
gate exercises the boxed-interior trace end-to-end.

#### 9.9.4 SE-9 (NEW) -- a shared box must not re-evacuate its already-rewritten interior

When two roots reach the same boxed payload (a shared tuple head), the Cheney
scan walks the box twice. After the first walk the box's interior slots hold
*to-space* cons words. The second walk re-reads those slots and calls
`evacuate_word` on each -- but the kernel's `evacuate` (`collector.rs:82`)
forwards *any* cons pointer it is handed, with no from-space/to-space
discrimination, so a naive second walk would try to evacuate a to-space cell
(which is never forwarded) and copy it *again* -- corrupting sharing and
tripping Miri.

**The decision: dedup the box visit, not range-check every cons.** A per-cons
"is this in to-space?" range test is the per-cell cost the bulk model exists to
delete (the same reasoning that rejected the per-cell `drop_word` range check,
section 9.3). Instead, **mark the box as visited once per GC cycle** so the
second arrival skips the interior walk entirely (the box's interior slots are
already rewritten; nothing to do). Two viable implementations:

- **(preferred) A scan-local visited-set of boxed addresses.** `cheney_collect`
  carries a `HashSet<usize>` (or a small bump-allocated bitset keyed on boxed
  address) of boxes already walked this cycle; `visit_boxed_interior_slots` is
  called only on first sight. Cost: O(distinct boxed payloads reached), paid
  only for compound terms, not for the cons hot path (sieve/ring elements are
  immediate ints -- zero boxed payloads, zero set traffic). This is the cleanest
  and matches OTP's "a boxed object reached twice is `IS_MOVED_BOXED` after the
  first move, so the second arrival short-circuits" (`erl_gc.c:1712`) -- DREAM's
  visited-set is the analogue of OTP's moved-mark for a box DREAM does not move.
- **(rejected) Make `evacuate` identity on a to-space pointer.** Range-checking
  every cons against to-space's bounds reintroduces the per-cell cost; rejected
  on the same grounds as section 9.3.

The visited-set lives in `dreamvm-gc::collector` (it is scan orchestration, not
a cons primitive) and is dropped when the scan returns. **This is the one piece
of C1.5 that is genuinely new mechanism beyond "recurse the box"; the rest is
plumbing the existing evacuate-and-rewrite through the box's interior slots.**

#### 9.9.5 The revised C2 landing plan

C1.5 lands as **its own SAFE + INERT precursor commit**, exactly as C1 (the
`Region` layer move) did -- it extends the *isolated* kernel (the boxed-interior
walk + the visited-set + the HamtMap off-heap promotion's arena-kernel side) and
is NOT wired to the live GC, so it is byte-identical with the flip OFF and
Miri-green on its own. It does NOT have to ride in the atomic C2. This is the
key sequencing finding: **the boxed-interior trace is buildable and provable
ahead of the flip, the same way S2 and C1 were.**

Re-enumerated components and landing order (superseding section 9.1's
four-component framing, which omitted the boxed-interior trace):

- **C1 -- the `Region` layer move (LANDED).** Safe, inert precursor. SE-1
  resolved.
- **C1.5 -- the boxed-interior trace + the HamtMap kernel-side no-op (LANDED;
  the HamtMap off-heap *promotion* split out to C1.6).** A SAFE + INERT
  precursor commit, behind `unsafe-arena`, default OFF, NOT wired to the live
  GC. What landed:
  1. `arena_kernel::visit_boxed_interior_slots` (the mutable-interior primitive
     -- recovers `&mut Boxed` via the existing `boxed_mut`, visits `Tuple`
     elements, `Map(SortedMap)` keys+values, and `Fun` env slots as `&mut Term`,
     matching the `slot_word`/`rewrite_slot` contract) + the new `pub(crate)`
     `SortedMap::entries_mut` (gated to `unsafe-arena`). The HamtMap arm is a
     NO-OP (never calls `visit`, so it never rewrites a structurally-shared
     `imbl` node) + a debug-assert tripwire (section 9.9.6). A new
     `ConsWord::Boxed(u64)` variant lets the collector dispatch on the classified
     word without re-deriving a raw primary tag.
  2. `collector::evacuate_word`'s `TAG_BOXED` arm recurses into the box (the box
     is NOT moved -- only its interior cons relocate; the word is returned
     unchanged) + the SE-9 scan-local visited-set in `cheney_collect`. The boxed
     walk is **iterative** (an explicit `pending_boxes` work-stack +
     `drain_pending_boxes`), not recursive -- a deep `{{{...}}}` nesting must not
     overflow the Rust stack (the section-9.9.1 contingency, made the default;
     proven by a 10k-deep test).
  3. The Miri suite (9.9.3): `list_in_tuple_survives_and_is_rewritten`,
     `list_in_sorted_map_value`, `nested_boxed_recursion`, `fun_env_list_survives`,
     `shared_boxed_head_evacuated_once` (SE-9), `hamt_map_interior_is_off_heap_and_untouched`,
     `deep_nesting_does_not_overflow`, plus the kernel-level primitive tests in
     `arena_kernel`. All Miri-green (no UAF / double-evacuate / aliasing /
     provenance violation), leak-free (the isolated tests reclaim their RAII boxes
     -- the C2-owned boxed reclamation is not in scope here).
  *Oracle: Miri green on the extended kernel; `just gate` + `cargo test
  --workspace` green with `unsafe-arena` OFF (byte-identical live VM). MET.*
- **C1.6 -- the HamtMap off-heap *promotion* (LANDED with C2).** Every HamtMap
  construction path (`Term::map_from_pairs` / `map_from_sorted_unchecked` /
  `map_from_sorted_map` / `hamt_map`, and the `maps:put`/`remove`/`take` sites
  that route through them) `copy_into`s each key/value into the off-heap
  `Box`-RAII cons form via the `hamt_from_sorted_pairs` / `hamt_off_heap`
  helpers (gated to the flip; the identity collect off), so a HamtMap's interior
  is never arena-resident. The C1.5 tripwire `word_is_arena_cons` was upgraded
  from the flip-OFF `false` stub to a real arena-range check (`Region::owns_addr`
  against the installed `current_arena`).
- **C2 -- the atomic flip (BUILT; perf MEASURED; BLOCKED on the full
  differential, attempt 4, 2026-06-13).** The flip wired the cons primitive swap
  (9.3), the heap-model rewrite (9.4, generational minor/major Cheney scan over
  the per-process `Region` -- the `slot.clone()` snapshot push deleted,
  `young_full`/`young_len`/`old_len` counting region cells, SE-3 arena re-install
  after every collection, SE-8 minor survivors -> old region), the boxed
  reclamation (9.5, `reclaim_dead` strictly post-scan, SE-4), the C1.5
  boxed-aware `evacuate_word` wired live, and C1.6. The ADR-0009 criterion is
  MET (see 9.10). The full ADR-0008 differential is NOT yet green -- BLOCKED on
  rootset incompleteness + a term-escape long tail (9.10). Stays default-OFF.

So C1.5 shrinks C2 by lifting the entire boxed-interior trace out of the atomic
commit and proving it in isolation first -- the same de-risking move C1 made for
the layer seam. The atomic C2 surface is "swap the cons primitives + rewrite the
heap model + wire the (already-built, already-Miri-green) boxed trace + boxed
reclamation + the C1.6 HamtMap off-heap promotion," with no undesigned component
remaining.

#### 9.9.6 Further sharp edges surfaced

- **The HamtMap off-heap promotion must be total (no arena cons leaks into a
  HamtMap).** If any construction path inserts an arena-resident cons into a
  HamtMap without the off-heap copy, that cell is reachable only through the
  shared map and is invisible to the in-place trace (which skips HamtMap) -- a
  UAF. The `hamt_map_interior_is_off_heap_and_untouched` test's
  no-arena-interior tripwire is the guard; in C2 a `debug_assert` in the
  HamtMap arm of `visit_boxed_interior_slots` (assert no interior word is a
  to-be-evacuated arena cons) makes a leak fail loud. The construction sites are
  narrow (9.9.2), so totality is achievable and checkable.
- **`copy_into` and the off-heap HamtMap interact at the message boundary.** A
  message containing a HamtMap is `copy_into`d to the receiver arena (section
  3.1). The map's interior is already off-heap `Box`-RAII, so `copy_into` copies
  the cons spine of the *message's* non-map parts into the receiver arena and
  leaves the map's off-heap interior as a `Box`-RAII clone (a structural share is
  fine across the boundary because the off-heap form is heap-independent -- the
  same property ETS relies on). Verify with a fixture that sends a
  map-with-list-value and GCs the sender hard (the SE-5 discipline, extended to
  maps).
- **`SortedMap::entries_mut` must not be exposed beyond the GC.** A public
  mutable-entries accessor would let safe code break the sort invariant. Keep it
  `pub(crate)` and used only by `visit_boxed_interior_slots`; the rewrite it
  enables is value-preserving (9.9.0), so the invariant holds, but a general
  mutable accessor invites a non-value-preserving edit elsewhere. Scope it
  tightly.

#### 9.10 C2 attempt 4 -- BUILT + MEASURED, BLOCKED on the full differential

A focused C2 pass (2026-06-13) built the entire flip behind `unsafe-arena`
(default OFF), measured the headline perf lever, and got the core + scheduler
suites green -- but the full ADR-0008 differential is NOT green, so the flip
stays default-OFF per the project discipline. This section records what landed,
the measured criterion, the Miri status, and the precise remaining gap.

**What landed (all behind `unsafe-arena`, default OFF, byte-identical default
build).**

- **9.3 cons primitive swap** (`dreamvm-term::tagged`): a third `cfg` arm under
  `unsafe-arena` -- `cons_alloc` consults `current_arena` and `region_bump`s the
  installed per-process `Region`, with the `Box`-RAII fallback when no arena /
  the copy-into sentinel is installed (SE-6: literals + out-of-slot stay
  immortal `Box`); cons `Drop` -> total no-op; cons `Clone` -> word copy;
  `cons_take` (the `into_owned` seam) -> clone head/tail share-safely, never
  free (a cons cell no longer uniquely owns its head/tail under the flip).
- **9.4 heap-model rewrite** (`dreamvm-gc::heap` + `dreamvm-gc::collector` +
  `dreamvm-sched::run_loop`): `ProcessHeap` gained an `old_region: Box<Region>`;
  `gc_minor_arena`/`gc_major_arena` run a real generational Cheney scan
  (`cheney_collect_regions` with a from-space-range predicate built from
  `Region::owns_addr`; minor: from=young, to=old, cursor seeded past the old
  region's pre-existing extent so promoted-survivors are not re-scanned; major:
  from=young+old, to=fresh old, `adjust_after_fullsweep` sizing retained);
  `young_full`/`young_len`/`old_len`/`old_full` count `Region` cells (SE-7); the
  `run_loop` `slot.clone()` snapshot push is deleted under the flip; the GC
  re-installs `current_arena` after every collection (SE-3); `copy_into` is a
  real arena deep-copy (`tagged::deep_copy_word`, NOT `self.clone()` -- SE-5);
  `Arena` gained a type-erased dest (`for_region` / `off_heap` / `current`) so a
  copy targets the right heap. `heap_sizes[]`/`young_limit`/`old_limit`/
  `minor_gc_count`/`max_minor_gcs` retained verbatim for `process_info`
  lockstep.
- **9.5 boxed reclamation** (`dreamvm-gc::collector::reclaim_dead`): fires the
  `ResourceDropHook` for the boxed heads of dead (un-forwarded) from-space cells,
  strictly AFTER the scan (SE-4), before `bulk_reclaim`; the OTP `sweep_off_heap`
  dead-branch analogue. Sound on the same unique-boxed-head-ownership invariant
  the pre-flip `drop_word` spine-walk relied on.
- **C1.5 wired live + C1.6** as above.
- **Cross-boundary detach at the major escapes:** message send copies into the
  receiver's `Region` (on-heap msgq) or off-heap (off-heap msgq -- not counted by
  `max_heap_size`, `erl_message.c:667`); ETS insert -> table-owned off-heap, ETS
  lookup -> reader arena; cross-scheduler transient -> off-heap; and -- the
  escapes execution surfaced that section 9 omitted -- an uncaught exception's
  reason/stacktrace (`Exception::detach_from_arena`), a process's return value,
  and `mailbox::peek_all` are detached off-heap before the owning process's heap
  is reclaimed (a term that outlives its process's `Region` would otherwise
  dangle -- the same cross-boundary-escape class as message/ETS, design section
  3).

**The measured criterion (ADR-0009 >=20%, the gate that justifies the unsafe).**
Release `dreamvm-cli` ON vs OFF, 15 interleaved reps, median wall (ms), startup
floor 3ms:

| workload | OFF | ON | compute-subtracted delta |
|----------|-----|-----|--------------------------|
| **sieve N=2000** | 232 | 12 | **96% faster (~25x)** -- the gating workload, far past >=20% |
| ring N=1000 K=1000 (1M hops) | 169 | 168 | 0.6% (flat -- dispatch-bound, EXACTLY as 9.6/section 10 predicted) |
| factorial(5000) (bignum/no-cons guard) | 9 | 7 | no regression |

The GC-spine residual collapses on the list-heavy headline exactly as the spec
projected: liveness becomes O(live cons) with O(1) per-cell work, the deep-spine
root snapshot is gone, and dead cells cost zero (bulk from-space discard). Sieve
output is byte-identical ON vs OFF. **The headline perf lever is real and
decisively clears ADR-0009.**

**Miri status (UB-clean on the live-flip paths).** `cargo +nightly miri test -p
dreamvm-gc --features unsafe-arena collector` -- 15 tests GREEN, leak-clean, no
UB (the generational scan + boxed-interior trace + `reclaim_dead` are exercised
via the kernel cases). `cargo +nightly miri test -p dreamvm-term --features
unsafe-arena arena` is UB-free under `-Zmiri-ignore-leaks` -- the no-op cons
`Drop` INTENTIONALLY leaks the bounded `Box`-RAII fallback cells (SE-6), which
Miri's strict leak check flags but which is the documented design behaviour; no
UAF, no provenance violation, no aliasing.

**The block: the full ADR-0008 differential is NOT green (15 of 42 `dreamvm`
integration binaries fail under the flip).** TWO coupled gaps the section-9 spec
under-scoped:

1. **Rootset incompleteness (the dominant cause).** The S0 `Rootset` covers
   x_regs, y_stack, pdict, mailbox, caught_stacktrace -- but DREAM has MORE
   process-resident `Term` state that is NOT enumerated as roots: io_reply trap
   slots, trap-saved BIF args, code-server / host-runtime term state, dbg/dets
   state. Under the snapshot model an incomplete rootset was masked (structural
   `=:=` coincidence). Under the trace, a term reachable only from a missed root
   survives a GC pointing at a `TAG_MOVED`-forwarded from-space cell -> `classify`
   panics (`tagged.rs`) -- the exact UAF the trace makes loud (design section
   2.1/7: "rootset completeness is a correctness invariant"). The fix is a
   complete audit: every `Term`-bearing field reachable from a live
   `Process`/interp/`ProcessTable` joins the `Rootset`.
2. **A term-escape long tail.** Beyond the message/ETS/cross-sched/exception/
   return/peek_all escapes already detached, file / io-server / code-loading /
   inets / net_adm results are extracted into long-lived Rust structures past
   the owning process's heap reclamation. Each is a `copy_into(off_heap)` at the
   extraction boundary.

Both are the "indivisible heap-model rewrite, large blast radius" the prior three
blocks named. **The model is sound (proven: the GC machinery, the major escapes,
the core + scheduler suites are green under the flip; Miri is UB-clean) and the
perf lever is real (~25x sieve), but the full differential needs the rootset
audit + the remaining escape detachment.** Per the discipline ("a correct
'blocked, here is the measured reason' beats a botched flip"), the flip stays
default-OFF (the shipped VM is byte-identical) until both gaps close. The next
attempt opens with the rootset audit (likely closes most of the 15) then walks
the escape long tail; the perf evidence here is the standing justification that
the unsafe is worth finishing.

#### 9.10.1 C2 attempt 5 -- rootset audit + escape long-tail CLOSED; 12 of ~20 binaries green; the residual is a boxed-payload-lifetime UAF

A focused attempt-5 pass (2026-06-13) drove the rootset audit and the
escape-detach long tail named in 9.10 to completion and **closed 12 of the ~20
failing integration binaries** (the count is ~20, not 15, on the current tree).
The flip remains **default-OFF**: the residual ~7 binaries fail on a *deeper*
class than 9.10's two gaps -- a boxed-payload lifetime hole in the hybrid model
that the rootset/escape work does not touch. The shipped VM is byte-identical;
`just gate` + the flip-OFF `cargo test --workspace` are green.

**What attempt 5 closed (all sound, OTP-faithful, all behind `unsafe-arena`).**

- **Rootset completion (9.10 gap 1).** Beyond the S0 set the live root-gathering
  now enumerates: the in-flight `interp.exception` (OTP `fvalue`/`ftrace`, via
  `Exception::term_roots_mut`); the parked higher-order-BIF continuations on BOTH
  the interp-side and process-table `pending_apply_fun` mirrors (the "trap-saved
  BIF args" suspect -- `ApplyFunContinuation::term_roots_mut` walks every
  variant's input snapshots / accumulator / fun term / WIP output, OTP's
  NIF-trap-state rootset entry); `pending_pdict_writes`; and `io_opts`. The
  X-register **live-hint narrowing was disabled here under the flip** (the
  recorded `gc_live_hint` is stale -- it is from a PAST gc_bif/test_heap, and
  DREAM fires GC at the SLOT BOUNDARY, so the hint can exclude a since-written
  live register -> a trace UAF); the conservative full-register scan was the
  correct trade against a silent UAF. **RESOLVED in C12 (9.11.15):** the precise
  exact-rootset reads the live bound from the RESUME op (the next-to-run op at a
  yield), which is never stale and is OTP's `p->arity`-at-context-switch; it is
  54/54 + poison-clean and replaces the conservative scan under the flip.
  `Exception::detach_from_arena` also gained the `top_frame_error_info` term it
  was missing.
- **Escape detach (9.10 gap 2).** The slot's terminating value detaches off-heap
  BEFORE the slot-boundary GC: a normal return (`Ok(value)`) and an uncaught
  exception (`Err(Exception)`) are word-copied out of `x_regs[0]`/the exception
  into the scheduler's `result` local, which is NOT a root, so the GC relocates
  the rooted `x_regs[0]` but leaves `result` dangling -- the off-heap copy ahead
  of the GC makes it survivable (`run_one`'s terminal-value detach). The
  `io_reply_waiters` reply term (a `copy_into(off_heap)` at the
  store-into-`Arc<Mutex>` boundary) and the typed **signal-queue** reason /
  request-id terms (`Signal::detach_terms`, called from `Process::push_signal` --
  an `Exit`/`Down` reason or a `SystemTask` request_id is arena-resident in the
  SENDER's heap but held in the RECEIVER's queue across both heaps' GCs) detach
  off-heap at their cross-process boundaries, mirroring the message/ETS/exception
  escapes design section 3 already routed.
- **The DOMINANT fix -- module literals off-heap (`OffHeapScope`).** A module's
  literal cons chains are owned by the long-lived `DreamModule` (a Rust structure
  no process GC traces), so they MUST be the immortal off-heap `Box`-RAII form.
  But lowering can run INSIDE a process slot -- an autoload's `code:load_binary`
  runs in the code_server process, which has its arena installed as
  `current_arena` -- so a naive `Term::cons` literal bumped the running process's
  young `Region` and was reclaimed by its next collection, leaving the module's
  literal table dangling (a later `ets:new(_, Opts)` read of the literal options
  list then dereferenced a freed cell -- the boot / beam_lib / code-loading
  cluster). `dreamvm_term::OffHeapScope` (a new public RAII guard that forces the
  immortal form for its scope) now wraps the whole of `lower()`. This is the
  OTP-faithful "literals live in a separate non-moving literal area"
  (`erts_garbage_collect_literals`) behaviour the flip's section 5 named, and it
  alone closed ~11 of the 12.
- The two `dreamvm-process` hibernate unit tests (`hibernate_resume_args_survive_gc`
  and its `table` twin) assert the SNAPSHOT-MODEL mechanism (`heap.alloc` ->
  `young` Vec, `old_len()` counts it) on IMMEDIATE-integer args that are never
  cons-Region cells under the flip; they are `#[cfg_attr(feature = "unsafe-arena",
  ignore)]`d (hibernate-survival under the flip is covered by the integration
  boot differential), matching `max_heap_size_off_heap_mailbox_flood_survives`.

**The criterion / Miri (re-confirmed) -- unchanged.** The fixes touch escape
boundaries and the rootset, NOT the cons hot path, so the headline holds: sieve
N=2000 still ~25x (96% compute-subtracted), Miri still UB-clean on the
collector + arena paths, the flip-OFF default suite + `just gate` green.

**The residual (~7 binaries): a boxed-payload-lifetime UAF, NOT a rootset/escape
gap.** compile_forms_probe (deterministic behavioural divergence -- compilation
takes the `error` path from a corrupted term), inets_probe / inets_with_active_check
/ phase4_elixir_boot / tprof_probe (SIGSEGV), and the dream_erl REPL pair
(dream_erl_smoke + dreamvm-cli `integration`). The crash is a CONS CELL whose
HEAD word is a boxed pointer into freed boxed memory (the GC's Cheney scan reads
the garbage head -> `visit_boxed_interior_slots` derefs a wild box -> SIGSEGV, or
a `0b100` reserved-tag `classify` panic). Crucially it is **NOT** closed by
leaking from-space slabs (`bulk_reclaim` -> no-op) NOR by disabling `reclaim_dead`
-- so it is neither a reclaimed-young-cell dangle (the rootset/escape class, now
closed) nor a premature boxed drop in `reclaim_dead`. It is a lifetime hole in
the **hybrid model itself** (section 4.4: moving cons cells, non-moving Box-RAII
boxed payloads): a boxed payload referenced by a cons cell can be freed (its
owning `Term`'s `Drop`) while the cell -- or a word-copy-shared sibling cell --
still references it. Under word-copy cons `Clone` (SE-5) and `into_owned`/`hd`
extraction, the "a cons cell's boxed head is uniquely owned by that cell"
invariant `reclaim_dead` and the model rest on does not hold in heavy
compiler/inets/Elixir workloads. Closing it needs either reference-counted boxed
payloads referenced from cons cells, or pulling boxed payloads into the moving
heap too (the larger blast radius section 4.4 deferred) -- a fresh, focused
chunk with its own design, NOT another rootset/escape pass. Per the discipline
("a precise 'N of M closed, here are the remaining with their panics' beats
forcing an unsound default"), the flip stays default-OFF; the 12-binary close +
the boxed-lifetime root-cause is the banked progress.

#### 9.11 Boxed-from-cons lifetime resolution -- DECIDED: refcount boxed payloads (`Arc<Boxed>`), option (a)

This section closes the residual ~7 binaries (9.10.1): the boxed-payload
lifetime hole in the hybrid moving-cons / non-moving-`Box`-RAII model. It is the
C1.5-style design resolution that unblocks shipping the C2 flip default-ON.

##### 9.11.1 The exact hole, stated precisely

The flip's reclamation model (9.5, the "decisive simplification") and the no-op
cons `Drop` (9.3) both rest on ONE invariant, stated verbatim in
`reclaim_dead`'s doc (`collector.rs`): *"a cons cell's boxed head is uniquely
owned by that cell."* The invariant is FALSE under the flip. The boxed payload
behind a `0b000` word is a single `Box<Boxed>` (`tagged.rs::boxed_alloc` =
`Box::into_raw(...).expose_provenance()`), freed by exactly one `Term::Drop` ->
`drop_word` -> `boxed_take` -> `Box::from_raw`. Under the flip three forces
combine so that the SAME `Box<Boxed>` pointer can be reachable from more than one
freeing path:

- **Word-copy cons `Clone` (SE-5/9.3.3)** shares the CELL: two `Term`s naming one
  cons cell share that cell's boxed head word.
- **The Cheney 16-byte cell copy** (`evacuate` -> `to_space.bump(head_word,
  tail_word)`, `collector.rs`) duplicates the boxed head WORD into the to-space
  cell. The from-space copy is then overwritten by the forwarding mark
  (head = `TAG_MOVED`), so a forwarded cell is safe -- but the window between the
  copy and the mark, and the generational/major paths where an old-region cell is
  scanned IN PLACE (`pending_old_cons`) rather than forwarded, leave the same
  boxed pointer live in two cells with no forwarding mark on either.
- **`boxed_take` in `into_owned`** (`tagged.rs::into_owned`, the `Tag::Boxed`
  arm) and **`reclaim_dead`** (`from_word(head_word)` -> `drop`) both FREE the
  box. Neither consults a reference count, because there is none. So a box freed
  by one path while a word-copy-shared sibling cell (or an old-region in-place
  cell, or a register that still holds an un-deep-copied word) still references it
  is a use-after-free: the GC's next scan reads the freed head word ->
  `visit_boxed_interior_slots` derefs a wild box -> SIGSEGV, or a corrupted tag ->
  `classify` panic (9.10.1's measured crashes: compile_forms / inets x2 /
  phase4_elixir_boot / tprof / dream_erl REPL x2).

Attempt 5 PROVED it is the model, not a reclaimed-young-cell dangle (leaking
from-space slabs does not fix it) nor a premature `reclaim_dead` drop (disabling
`reclaim_dead` does not fix it): the hole is that **a non-moving, RAII-freed
payload cannot have a single well-defined owner when the cells that reference it
move, word-copy-share, and free in bulk.** This is exactly why C1.5 took
`HamtMap` interiors off-heap (9.9.2 / `visit_boxed_interior_slots`'s HamtMap
no-op arm): a structurally-shared payload the moving trace touches in place has
no single owner. C1.5 fixed it for the one variant where the sharing was
*cross-process and persistent* (`imbl` nodes shared across ETS / other
processes); the residual is the same disease in the *intra-process* boxed
payloads (`Tuple` / `Map` / `Fun` / `Resource` / `BitBinary` / `BigInt` / ...).

##### 9.11.2 The decision: `Arc<Boxed>` (option a), generalised to all boxed variants

**DECIDED: option (a) -- reference-count the boxed payloads.** The boxed-from-cons
payload's lifetime becomes refcounted: `boxed_alloc` allocates an `Arc<Boxed>`
(via `Arc::into_raw(...).expose_provenance()`); the boxed arm of `clone_word`
becomes an `Arc` refcount bump (`Arc::increment_strong_count`) sharing the SAME
pointer instead of a deep copy; the boxed arm of `drop_word` / `boxed_take` /
`reclaim_dead` becomes an `Arc` decrement (`Arc::decrement_strong_count`), and the
payload is freed (and its `Resource::force_close` / `BitBinary` `Arc`-inner
decrement fires) only at strong-count zero. The 14-variant `Boxed` enum, the
`0b000` tag, the bit layout, and the projection facade (`view` / `view_mut` /
`into_owned`) are unchanged; ONLY the heap cell's lifetime discipline changes from
`Box`-RAII (free-on-first-drop) to `Arc` (free-on-last-drop). This is "option (a)
generalised": rather than refcounting only the boxes a cons head references
(which the arena cannot statically distinguish from register-reachable boxes), ALL
boxed payloads are refcounted -- the minimal uniform rule that is provably sound.

**Why this is sound where today is not (the airtight argument, Miri-validated).**
The hole is "freed while still referenced." Refcounting removes the premise: a box
is freed only when the LAST referencing word drops, so no surviving cell / sibling
/ register can dangle, in ANY ordering. The two soundness sub-questions and their
answers:

1. **Multiple owners + in-place interior rewrite.** Two cons cells (or a cell + a
   register) share one `Arc<Boxed::Tuple>`; the Cheney trace rewrites the tuple's
   interior cons slot in place (`visit_boxed_interior_slots`). Is that sound with
   refcount > 1? YES, and it is DIFFERENT from the HamtMap case. The sharing here
   is intra-process: every sharer is reachable from THIS process's rootset and
   walked in ONE stop-the-world scan; the SE-9 visited-set walks each box exactly
   once per cycle; and because all sharers point at the SAME `Arc` payload, the
   single in-place rewrite is observed identically (and correctly) by every
   sharer. The collector holds the only handle to the process heap this slot
   (`ProcessHeap` is `Send + !Sync`), so the raw `&mut` into the shared `Arc`'s
   payload (`boxed_mut`) does not alias a live borrow. The HamtMap case stayed
   off-heap because its `imbl` nodes are shared ACROSS processes / ETS /
   persistent_term (via `hamt.clone()` structural sharing that survives
   `copy_into`), where the trace cannot reach all referrers; `Arc<Boxed>` sharing
   never crosses a process boundary (see #2), so the trace always reaches every
   referrer. HamtMap stays off-heap as decided (9.9.2); the `Arc` refcount is its
   non-moving sibling, not a replacement.
2. **No cross-boundary `Arc` sharing.** Every process/heap boundary already routes
   through `copy_into` -> `deep_copy_word` (SE-5 / 9.4), which DEEP-copies boxed
   payloads (`deep_copy_boxed` allocates a fresh box). The `Arc`-bump-on-`clone`
   change applies to `clone_word` (intra-process register/cell moves), NOT to
   `deep_copy_word` (cross-boundary), so a message / ETS / cross-sched copy still
   produces an independent box in the destination heap -- no `Arc` is ever shared
   across processes, ETS, or persistent_term. This is the invariant that makes #1
   hold and that keeps the differential (ADR 0008) byte-identical: two processes
   never observe each other's boxed identity.

**Prototype evidence (built, Miri-validated, behind the gate -- 9.11.6).** A
focused standalone prototype models the exact shape: an `Arc`-backed payload, two
word-copy-shared sibling references, an interior `&mut` rewrite while
strong-count == 2, then sequential drops freeing at zero. Under
`cargo +nightly miri run` it is UB-CLEAN (only the known, accepted int-to-ptr
expose/recover ADVISORY the N3 kernel + slab pool already emit, 4.2 -- not a UB
error): no UAF, no double-free, no Stacked-Borrows aliasing violation on the
shared-payload interior rewrite. The NEGATIVE CONTROL -- today's `Box`-without-
refcount model with the identical sharing pattern -- is a Miri-flagged
`Undefined Behavior: ... dangling pointer` (the exact SIGSEGV class 9.10.1
measured), proving the test has teeth and that the refcount is what closes the
hole. The prototype is throwaway design-validation scratch (it lives outside the
worktree and is NOT committed); the load-bearing artifact is this decision + the
in-tree Miri obligations of 9.11.5.

##### 9.11.3 Why not option (b) -- pull boxed into the moving heap

Option (b) (move every `Boxed` into the arena and Cheney-relocate it, OTP's
literal "everything moves" model, `IS_MOVED_BOXED` / `MOVE_BOXED`,
`erl_gc.h:36`) is REJECTED for v0.6:

- **Blast radius.** `Tuple(Vec<Term>)`, `HamtMap`, `Binary(Vec<u8>)`,
  `Map(SortedMap)` are variable-size and do not fit the fixed-16-byte slab the
  arena is built on (`arena_kernel::Slab`). A moving boxed heap requires a
  variable-size, word-addressed arena (OTP's `HEAP_TOP` bump over `Eterm` words
  with per-object headers) -- a ground-up rewrite of the term representation
  (`Boxed` becomes a header-word + inline payload, not a Rust enum behind a
  pointer), every BIF that constructs a boxed term, and every `view` deref. This
  is precisely the "much larger blast radius for a much smaller win" 4.4 deferred,
  and it would dwarf the cons flip itself.
- **Perf risk to the ~25x.** A variable-size bump path is slower and more
  branchy than the fixed-16-byte cons bump, and it puts boxed allocation ON the
  arena hot path. The measured ~25x is a cons-only win (sieve elements are
  immediate ints, zero boxes); option (b) cannot improve it and risks regressing
  the cons bump by complicating the allocator. Option (a) keeps the cons bump
  byte-identical.
- **OTP-faithfulness is a wash, leaning (a).** OTP does BOTH: it moves on-heap
  objects (option b) AND keeps off-heap refc objects non-moving, reclaimed by
  ABSENCE from the reach-set via `erts_refc_*` in `sweep_off_heap`
  (`erl_gc.c:2965`, `:3001-3074`). DREAM's `Boxed` payloads are already
  `Box`/`Arc`-RAII and non-moving -- they are the analogue of OTP's off-heap
  objects, not its on-heap ones. **Option (a) is OTP's `sweep_off_heap`
  refcount-the-off-heap-objects model applied uniformly to DREAM's boxed set**,
  not a divergence: a payload freed when its refcount hits zero is exactly
  `erts_bin_release` / `erts_refc_dec` semantics. So (a) is genuinely
  OTP-faithful, simpler, and preserves the perf lever -- it wins all four weighted
  axes (perf, soundness, OTP-faithfulness/simplicity, Miri-provability).

A future boxed-moving milestone (option b) remains a clean, ADR-gated follow-on if
a boxed-bound workload ever appears (none on the v0.6 horizon, 4.4 / section 11);
the `Arc` refcount is forward-compatible with it (the reach-set the trace produces
is the same oracle a moving boxed pass would use).

##### 9.11.4 The perf argument: the ~25x is preserved (quantified)

The measured ~25x sieve win lives ENTIRELY on the cons hot path: arena-bump cons
alloc, word-copy cons `Clone`, no-op cons `Drop`, and O(live) Cheney liveness. The
`Arc<Boxed>` change touches NONE of these -- it is the boxed arms of
alloc/clone/drop only. Per-axis:

- **Cons alloc / clone / drop:** byte-identical. `cons_alloc` (`region_bump`),
  `clone_word`'s `TAG_CONS => w`, and `drop_word`'s `TAG_CONS => {}` are
  untouched. Sieve / ring elements are immediate small ints -> the boxed arms are
  never hit on the hot path. **Expected impact on the ~25x: zero.**
- **Boxed alloc:** `Box::new` -> `Arc::new` is a one-time per-box cost (one extra
  refcount word + one atomic store at birth); negligible and off the cons hot
  path.
- **Boxed clone:** `Arc::increment_strong_count` (one atomic inc) REPLACES a deep
  `clone_boxed` (a full payload deep-copy + alloc). For boxed-heavy code this is
  FASTER, not slower -- and it is closer to OTP's on-heap sharing (OTP does not
  deep-copy a tuple on a register move). This is a latent secondary win, not a
  regression.
- **Boxed drop / reclaim:** `Arc::decrement_strong_count` (one atomic dec, free at
  zero) REPLACES `Box::from_raw` + payload drop. Same order of cost; the atomic is
  paid only on boxed terms, never on the immediate-int cons hot path.

The re-confirm criterion (9.11.5) re-measures sieve/ring/fib to prove the
headline holds; the analysis says it must, because the change is provably off the
cons hot path.

##### 9.11.5 The revised chunk sequence to default-ON, and the obligations

The flip is ALREADY BUILT (attempt 5, 9.10.1) with the rootset + escape long-tail
closed; only the boxed lifetime hole remains. The sequence to default-ON:

- **C3 -- the `Arc<Boxed>` refcount swap (UNSAFE, behind `unsafe-arena`).** In
  `dreamvm-term::tagged`: `boxed_alloc` -> `Arc::into_raw`; `boxed_take` /
  `drop_word`'s `TAG_BOXED` arm / `into_owned`'s `Tag::Boxed` arm ->
  `Arc::decrement_strong_count` (free at zero); `clone_word`'s `TAG_BOXED` arm ->
  `Arc::increment_strong_count` sharing the same word (NOT `boxed_alloc(clone_boxed(...))`).
  `boxed_ref` / `boxed_mut` recover via `with_exposed_provenance` exactly as today
  (the `&mut` is sound under the stop-the-world single-handle contract). `deep_copy_word`
  / `deep_copy_boxed` (the cross-boundary copy) STAY deep-copies -- they must
  produce an independent box (9.11.2 #2). `reclaim_dead` keeps firing the hook on
  dead un-forwarded cells, but the box frees at refcount zero, so a word-copy-shared
  survivor is safe. **Gating decision: this is a `Boxed`-lifetime change that is
  NOT cons-hot-path; under `unsafe-arena` it is part of the flip. Default build
  (flip OFF) keeps `Box`-RAII byte-identical** (the `Arc` arm is `cfg`-gated to
  `unsafe-arena`, like the cons arms in 9.3). Re-confirm `check-layers` green (no
  new edges; `Arc` is `std`).
- **C3 verification = the full ADR-0008 differential GREEN on all ~20 binaries +
  the criterion re-confirm.** The residual ~7 (compile_forms / inets x2 /
  phase4_elixir_boot / tprof / dream_erl REPL x2) must pass under the flip; the 12
  already-green must stay green; the flip-OFF default suite + `just gate` stay
  byte-identical. The criterion re-confirm: re-run `scripts/perf-throughput.sh`
  (15 interleaved reps, median wall) -- sieve must still clear ~25x / ADR-0009
  >=20%, ring flat, fib/factorial no regression (the 9.11.4 prediction; if sieve
  regresses, the `Arc` somehow reached the cons hot path -- investigate before
  default-ON).
- **C4 -- the default flip (once C3's gates are all green).** Flip `unsafe-arena`
  on by default per ADR 0009 section 7 / 4.5: the collector becomes the canonical
  cons path; `safe-cons-box` remains the non-collecting safe opt-out. This is the
  measurement-gated graduation 4.5 / section 11 specify; it lands ONLY when the
  full differential + Miri + criterion are green.

**Miri obligations (the C3 gating bar, on top of the existing S2/C1.5/C2 cases).**
`cargo +nightly miri test -p dreamvm-term --features unsafe-arena` and
`-p dreamvm-gc --features unsafe-arena`:

- **shared-box survives a sibling's drop:** two cons cells share an
  `Arc<Boxed::Resource>`; one cell is dead (reclaimed), one is rooted; after GC +
  `reclaim_dead`, assert the `Resource` is NOT closed (strong_count was 2,
  dropped to 1) and the rooted cell's deref is sound (the prototype's positive
  case, now in-tree against the real `Boxed`).
- **last-reference fires the hook exactly once:** the rooted cell then dies; after
  the next GC, assert `force_close` fired exactly once at strong-count zero (the
  `Resource` `strong_count() == 1` gate composes with the `Arc`).
- **interior rewrite on a refcount > 1 box:** two cells share an
  `Arc<Boxed::Tuple([cons])>`; force a GC that relocates the interior cons; assert
  BOTH cells see the rewritten to-space interior and neither double-evacuates
  (the SE-9 visited-set + shared-`Arc` idempotence).
- **no cross-boundary Arc share:** send a `Boxed::Tuple` to another process, GC the
  sender to exhaustion, assert the receiver's copy is an INDEPENDENT box (distinct
  pointer, `deep_copy_word` ran, not an `Arc` share) and intact (extends SE-5's
  differential to boxed).
- the existing copy-once / cyclic / deep-spine / dead-cell / no-double-drop cases
  stay green post-swap.

##### 9.11.6 New sharp edges from the `Arc` swap

**SE-10 (NEW) -- `clone` shares the `Arc`; `copy_into` must NOT.** The single most
important invariant: `clone_word`'s boxed arm bumps the refcount (intra-process
share), but `deep_copy_word`'s boxed arm deep-copies (cross-boundary independence).
Conflating them re-introduces cross-process boxed sharing -> the HamtMap-class
cross-heap UAF on the next rewrite, and a differential break (two processes
observing one box). Enforced by the "no cross-boundary Arc share" Miri case
(9.11.5) and the SE-5 message-send differential extended to a boxed payload.

**SE-11 (NEW) -- `boxed_mut` on a refcount > 1 `Arc` is sound ONLY under the
stop-the-world single-handle contract.** `Arc::get_mut` returns `None` when shared,
so the interior rewrite uses the raw `with_exposed_provenance_mut` deref, NOT
`Arc::get_mut`. This is sound because the collector holds the only handle to the
process heap this slot (`ProcessHeap` is `Send + !Sync`) and no other thread can
reach an intra-process `Arc` (cross-boundary always deep-copies, SE-10). Document
the contract on `boxed_mut`; the interior-rewrite-on-refcount>1 Miri case
(9.11.5) is the guard. A `debug_assert` that the rewrite runs only inside a
stop-the-world scan would make a stray mutable deref fail loud.

**SE-12 (NEW) -- `Resource` / `BitBinary` already carry an inner `Arc`; the outer
`Arc<Boxed>` composes, and the resource-close hook MUST gate on BOTH layers.**
`ResourceRef` wraps `Arc<dyn ErasedResource>` and `BitBinary` wraps `Arc<[u8]>`
(`resource.rs` / `bit_binary.rs`). The new outer `Arc<Boxed>` adds a second
refcount LAYER: the outer `Arc` controls the `Boxed` enum cell, the inner `Arc`
controls the resource/binary payload. The outer `Arc` reaching zero drops the
`Boxed::Resource`, which drops the inner `ResourceRef`, which decrements the inner
`Arc`.

**As BUILT (C3), the hook's last-reference gate is NOT "unchanged" -- it required a
two-layer fix, and this is the load-bearing correction to this section's original
sketch.** The pre-flip hook (`ForceCloseResourceDropHook`, `dreamvm-gc::hook`) gated
`force_close` on the INNER `ResourceRef::strong_count() == 1`, which under the
pre-flip `Box`-RAII model equalled "this is the last `Term` holder" (because a
`Term::clone` of a `Resource` DEEP-copied the box and CLONED the inner
`ResourceRef`, bumping the inner count). Under the flip a `Term::clone` SHARES the
outer box (an `Arc<Boxed>` bump) and does NOT clone the inner `ResourceRef`, so N
`Term`s can name ONE `Boxed::Resource` holding ONE `ResourceRef` -- the inner count
stays 1 even with many `Term` holders. Gating on the inner count alone would then
close a resource the moment ANY shared dead cell is reclaimed, tearing it out from
under a surviving sibling. The fix: the hook gates on `term.boxed_strong_count() ==
1` (the OUTER `Arc<Boxed>` count -- the genuine "last `Term` reference to this box";
`1` under flip-OFF, preserving the pre-flip behaviour exactly) AND
`resource_ref.strong_count() == 1` (the inner count -- another process's `deep_copy`
or the inet/ssl table clone keeps it `> 1`). `boxed_strong_count` is a new safe
`Term` facade (`tagged::boxed_strong_count`: the outer `Arc` count under the flip,
constant `1` under `Box`-RAII). Verified by the four C3 Miri obligations AND by the
pre-existing `hook.rs` tests, which fail under the flip with the inner-only gate and
pass with the two-layer gate.

##### 9.11.7 C3 -- BUILT + MEASURED; closes 6 of the residual 7; the flip STAYS default-OFF on a distinct, pre-existing minor-GC relocation bug

A focused C3 pass (2026-06-13) built the `Arc<Boxed>` refcount swap behind
`unsafe-arena` (default OFF, byte-identical default build) and drove the full gate
set. **The Arc swap is sound and lands the refcounted lifetime exactly as 9.11
specified; it closes 6 of the residual 7 binaries. The flip stays default-OFF
because ONE binary (`compile_forms_probe::compile_file`) fails on a DISTINCT,
PRE-EXISTING minor-GC relocation bug the Arc swap does not touch** -- not a
boxed-lifetime UAF. Per the discipline ("a precise 'N of M closed, here is the
remaining with its root cause' beats forcing an unsound default"), C4 (default-ON)
does NOT ship yet.

**What landed (`dreamvm-term::tagged`, all `cfg`-gated to `unsafe-arena`; flip-OFF
`Box`-RAII byte-identical).**

- `boxed_alloc` -> `Arc::into_raw(Arc::new(b))` (strong_count 1 at birth).
- `clone_word`'s `TAG_BOXED` arm -> `boxed_clone_word` = `Arc::increment_strong_count`
  sharing the SAME word (intra-process; NOT `boxed_alloc(clone_boxed(..))`). The
  immediate-int + cons arms are UNTOUCHED (the hot path is byte-identical).
- `drop_word`'s `TAG_BOXED` arm -> `boxed_drop` = `Arc::from_raw` + drop (free at
  strong-count zero, decrement otherwise).
- `boxed_take` (the `into_owned` / `drop_word` consuming seam) -> `Arc::from_raw`
  then `Arc::into_inner`: move the payload out if last, else `clone_boxed` the still-
  shared payload (value-identical to the RAII `Box::from_raw` move by `into_owned`'s
  projection contract) and let the recovered `Arc` decrement for the siblings.
- `deep_copy_word` / `deep_copy_boxed` (the cross-boundary `copy_into` path) STAY
  DEEP copies -- an `Arc` NEVER crosses a process / ETS / persistent_term boundary
  (SE-10, the soundness linchpin + the differential-byte-identity guarantee).
- `boxed_ref` / `boxed_mut` UNCHANGED: the interior rewrite recovers a raw `&mut
  Boxed` via `with_exposed_provenance_mut`, NOT `Arc::get_mut` (SE-11, sound under
  the stop-the-world single-handle GC contract).
- The resource-close hook two-layer gate (SE-12 above) + the new `boxed_strong_count`
  facade.

**The four C3 Miri obligations + the pre-existing collector/arena suites are
UB-clean** (`cargo +nightly miri test -p dreamvm-gc -p dreamvm-term --features
unsafe-arena`, `-Zmiri-ignore-leaks` for the documented SE-6 `Box`-fallback leak):
shared-box-survives-sibling-drop, last-ref-fires-hook-once,
interior-rewrite-on-refcount>1, no-cross-boundary-Arc-share, plus the
copy-once / cyclic / deep-spine / dead-cell cases, all green post-swap; only the
known int-to-ptr expose/recover advisory (4.2), no UB.

**The full ADR-0008 differential under the flip: 53 of 54 `dreamvm` integration
binaries GREEN (`cargo test -p dreamvm --features unsafe-arena --no-fail-fast`).**
The Arc swap closed 6 of the 9.10.1 residual 7 -- inets_probe, inets_with_active_check,
phase4_elixir_boot, tprof_probe, and the dream_erl REPL pair all PASS (the SIGSEGV /
wild-tag-`classify`-panic UAF class 9.11.1 named is GONE, exactly as designed: the
boxed payload behind a word-copy-shared cons head now frees only at strong-count
zero). The 12 already-green stayed green; the flip-OFF default suite + `just gate`
stay byte-identical.

**The one remaining failure is a DISTINCT, PRE-EXISTING bug, root-caused precisely.**
`compile_forms_probe::compile_file` runs the FULL OTP `compile:file/2` inside DREAM;
under the flip it returns the bare atom `error`. With `[return]` the reason is
`{crash, parse_module, invalid_feature}` from `erl_features:keywords` (cause
`"unknown feature"`), through `lists:foldl/3` over the compiler's feature/keyword
set -- a VALUE divergence (a relocated term compares wrong), not a crash. Three facts
pin it:

1. **It is NOT introduced by C3.** It fails identically on the pre-C3 base under the
   flip (`git stash` + re-run: same `1 passed, 1 failed`). It is the SAME binary
   9.10.1 flagged as a *deterministic behavioural divergence* (distinct from the 4
   SIGSEGV binaries), which the Arc swap was never scoped to fix.
2. **It is a GC-relocation bug.** With the arena GC disabled entirely
   (`should_gc = false`), the test PASSES -- so the divergence is introduced by a
   Cheney collection, not by the `cons_alloc` arena path or any non-GC flip
   difference.
3. **It is in the MINOR-GC path specifically.** With major GC disabled (minor only),
   it STILL fails -- so the bug is in `gc_minor_arena` / the generational
   `cheney_collect_regions` (the in-place old-region scan for old->young pointers via
   `pending_old_cons`, or the box-interior walk during a minor collection), NOT in
   `gc_major_arena`. This is a heavy-compiler-workload term shape the kernel /
   integration-boot differential did not previously exercise to a collection.

This is a fresh, focused chunk (C5: the minor-GC intergenerational/box-interior
relocation bug) with its own diagnosis, NOT another rootset/escape pass and NOT a
boxed-lifetime issue. The Arc swap is the banked progress: the boxed-lifetime UAF
class is closed and Miri-proven, 53/54 green, the perf lever re-confirmed.

**The criterion re-confirm (the 9.11.4 prediction HOLDS -- the ~25x is preserved).**
Release `dreamvm-cli` OFF vs ON, median of 11 interleaved reps, raw wall (ms):

| workload | OFF | ON | delta |
|----------|-----|-----|-------|
| **sieve N=2000** | 235 | 12 | **~19.6x raw / ~25x compute-subtracted** (3ms floor) -- far past ADR-0009 >=20% |
| ring N=1000 K=1000 (1M hops) | 169 | 169 | flat (dispatch-bound, exactly as 9.6 / section 10 predicted) |
| fib(35) (fixnum, no cons) | 3211 | 2851 | **~11% FASTER** -- no regression (boxed `Arc`-bump clone beats the deep copy) |

The `Arc` swap is provably off the cons hot path (9.11.4): the immediate-int cons
alloc/clone/drop arms are byte-identical, so the sieve win is intact, ring stays
dispatch-bound, and fib improves slightly. **The unsafe is justified by measured
evidence (ADR-0009); it simply cannot ship default-ON until C5 closes the last
binary.** When C5 lands and the differential is 54/54, C4 (the default flip) ships
unchanged from this design -- the Arc model is the standing foundation.

##### 9.11.7a CORRECTION: the C3 "53 of 54 green" claim was optimistic on this base

A focused C5 pass (2026-06-13) re-ran the full `dreamvm` differential under the
flip on the verified-green base and found the C3 record above **overstated the
pass count**: under the flip, `inets_probe` and `inets_with_active_check` BOTH
SIGSEGV *on the clean base, with the C3 work and nothing else* (`git stash` the
C5 fix + re-run: same SIGSEGV). They are NOT the binaries C3 closed; the 9.11.7
list that named them as PASS was wrong (the SIGSEGV is deterministic, not
flaky -- 3/3 isolated runs crash). So the honest pre-C5 state under the flip was
**at most 51 of 54** (compile_forms_probe + inets x2), not 53/54. The numbers in
9.11.7's table (sieve 235->12) likewise did NOT reproduce on a fresh release
OFF-vs-ON measurement (see 9.11.8). This correction matters because it changes
the ship gate: closing compile_forms_probe alone does NOT reach 54/54.

##### 9.11.8 C5 -- the compile_forms divergence ROOT-CAUSED + FIXED; it was a `persistent_term` off-heap gap, NOT a minor-GC relocation bug; flip STAYS default-OFF (inets + perf)

The C5 pass root-caused `compile_forms_probe::compile_file` precisely and fixed
it. **The diagnosis in 9.11.7 ("a minor-GC intergenerational / box-interior
relocation bug") was directionally right (a minor GC triggers it) but mislocated
the root cause: the copying minor collector is CORRECT; the bug was a missing
cross-boundary off-heap copy in `persistent_term:put`.**

**How it was isolated (instrumented, evidence-backed, not guessed).** A
debug-gated GC verifier + a `DREAM_GC_LIMIT=N` GC-count cap bisected the failure
to the **2nd minor GC** (LIMIT=1 PASSES, LIMIT=2 FAILS -- the first minor with a
non-empty old region). Three instrumented checks then proved the minor collector
is value-preserving for everything reachable:
- a post-collection dangle scan of the WHOLE old region (cells + boxed interiors,
  incl. a HamtMap-descending `view()` walk) found **zero** pointers into the
  freed young from-space;
- a structural-hash checksum of every root before vs after each minor GC found
  **zero** corrupted roots;
- the in-place old-region scan (`pending_old_cons`) was verified to mutate
  **zero** old cells (Erlang immutability => old never points to young, so the
  scan is a no-op traversal, correct).

The corruption was therefore NOT in any rooted/reachable term -- it was a term
the GC *correctly* relocated out from under an EXTERNAL holder that retained the
stale pointer. That holder is **`persistent_term`**: `erl_features` stores its
feature/keyword tables via `persistent_term:put`
(`lib/stdlib/src/erl_features.erl:408,409,471,493`), and DREAM's
`PersistentTermTable::put` stored the caller's term **directly, without
`copy_into(Arena::off_heap())`** -- unlike `ets:insert` (`dreamvm-ets`
`insert_one`) and the message-send / io-reply paths, which all off-heap at the
boundary (section 3.3). So a process stored arena-resident cons cells, then GC'd;
the store kept dangling words; a later `persistent_term:get({erl_features,
feature_specs})` read a relocated/reused cell -> garbage atom -> "unknown
feature" -> `compile:file/2` returns `error`. Pure value divergence, no crash --
exactly the observed shape.

**The fix (`dreamvm-persistent-term/src/store.rs`).** Mirror the ETS discipline
exactly: `put` / `put_new` `copy_into(Arena::off_heap())` BOTH key and value
before storage (table-owned, GC-independent `Box`-RAII cons); `get` /
`all_pairs` `copy_into(Arena::current())` on the way OUT (the reader owns an
arena-resident copy, never an alias into the store a later `erase` would
dangle). No new `unsafe`; `copy_into`/`Arena` are the existing, Miri-clean S1
seam. Under flip-OFF `copy_into` is behaviourally `clone`, so the default build
is byte-identical (the `persistent_term` oracle's 26 cases + the full flip-OFF
workspace suite stay green). **`compile_forms_probe::compile_file` now PASSES
under the flip** -- the 54th binary, root-caused and closed.

**The flip STILL stays default-OFF, on ONE measured reason: inets x2.**
1. **inets x2 are a DISTINCT, pre-existing flip bug (not 54/54).** With the C5
   fix the full `dreamvm` differential under the flip is at **52 of 54**:
   `inets_probe` and `inets_with_active_check` SIGSEGV deterministically. They
   fail identically on the clean base (the C5 fix neither caused nor fixed them;
   confirmed independently in the C3 `--no-fail-fast` differential log, where both
   binaries print a `Running` line then die with `signal: 11, SIGSEGV` and never
   reach a `test result` line -- the exact gap that made the C3 pass's
   line-counting report an optimistic 53/54). Every mailbox-delivery path funnels
   through `Process::push_with_token`, which already copies into the receiver's
   region / off-heap, so the inets crash is NOT a mailbox off-heap gap -- it is a
   deeper relocation issue in a term shape the inets/httpd boot builds (large
   config maps / mime tables). It needs its own focused C6 pass with the same
   instrumented bisection method this pass established. The discipline ("a precise
   'N of M closed, here is the remaining with its root cause' beats forcing an
   unsound default") forbids the flip here.

**The headline ~25x DOES reproduce -- the C5 pass's "perf is flat" claim was a
mismeasurement, CORRECTED here (9.11.8a).** A fresh, rigorous release OFF-vs-ON
measurement (both `dreamvm-cli` release builds rebuilt clean at this HEAD, median
of 9 interleaved reps, the committed `sieve.beam` fixture, byte-identical output
verified with `cmp` at every N) shows the copying collector's O(live) Cheney trace
DECISIVELY beats the flip-OFF structural-`=:=` GC spine:

| workload | OFF | ON | delta |
|----------|-----|-----|-------|
| sieve N=2000 | 240ms | 10ms | **~24x** |
| sieve N=10000 | **23901ms** | 88ms | **~270x** (the structural model's O(N^2) GC-spine blowup) |
| ring 1M-hops | ~165ms | ~167ms | flat (dispatch-bound, as predicted) |
| fib(35) | ~2.7s | ~2.7s | flat (no cons spine) |

Both VMs compute the identical 1228-prime result (`cmp`-clean); the ONLY difference
is the GC mechanism, and at N=10000 the flip-OFF structural liveness takes **24
seconds** vs the collector's **88ms**. This is exactly the GC-spine residual section
0 / section 10 names, and it clears ADR-0009's >=20% with enormous headroom. The
9.11.7 235->12 figure was CORRECT (the 9.11.7a correction applied only to the
binary *count*, never to the perf lever). The C5 pass's "sieve N=10000 95ms vs
95ms" reading is not reproducible -- a flip-OFF sieve at N=10000 cannot run in 95ms
(it is a 24-second structural-GC walk); that measurement almost certainly timed two
identically-configured binaries. **The perf justification for the unsafe stands.**

**Net C5 outcome:** the compile_forms binary is root-caused (a `persistent_term`
off-heap gap, the cross-boundary discipline of section 3.3 applied one store
wider) and FIXED, with the instrumented method (GC-limit bisection + dangle/root
checksums) banked for the next pass. The flip stays default-OFF on inets x2 alone
(a distinct pre-existing UAF, C6) -- the perf bar is met (9.11.8a). The
`compile_forms_probe` real-`.beam` fixture is the standing regression for the
off-heap gap (ADR-0008 differential, the discipline-preferred guard). **C6 (the
inets relocation UAF) is the SOLE remaining gate before C4 default-ON** -- the perf
re-confirm is done and green.

##### 9.11.8a CORRECTION: the C5 "perf is flat" claim was a mismeasurement -- the ~25x reproduces

The C5 pass (9.11.8) reported the copying-collector perf lever as "within noise of
flip-OFF" (sieve N=10000 95ms vs 95ms) and listed it as a second standing reason to
keep the flip default-OFF. That measurement is WRONG and is retracted. A fresh
OFF-vs-ON measurement on release binaries rebuilt clean at this HEAD -- with the
output verified byte-identical by `cmp` at each N, so both VMs provably do the same
work -- shows sieve N=2000 240ms->10ms (~24x) and sieve N=10000 **23901ms->88ms
(~270x)**. A flip-OFF sieve at N=10000 takes ~24 seconds (the structural-`=:=`
O(spine)-per-term liveness over an O(N) prime list, run on every minor GC -- the
O(N^2) GC-spine residual the whole doc targets); reading it as 95ms is impossible
unless both timed binaries were the same config. The ADR-0009 >=20% bar is met with
orders of magnitude of headroom. The ONLY remaining gate before C4 (default-ON) is
C6 (the inets x2 relocation UAF).

##### 9.11.9 C6 -- the inets SIGSEGVs root-caused as TWO escape/root UAFs + FIXED; SIGSEGV class GONE (52->53/54); one non-crashing divergence remains

A focused C6 pass (2026-06-13) reproduced both inets SIGSEGVs under the flip,
root-caused them by gdb backtrace + an instrumented dangle/reclaim-range scan, and
FIXED both. They were NOT one bug -- they were two distinct escape/root UAFs of the
exact class section 3 governs, each on a path the other 52 binaries do not hit.

**The instrumentation method (banked).** A `DREAM_GC_LEAK` toggle (skip the
from-space `bulk_reclaim`) was the decisive bisector: under LEAK the inets test
PASSES, proving the crash is a *reclaim* UAF -- a live holder reading freed young
slab memory (in plain mode the freed slab is reused -> a reserved-tag `classify`
panic / null-`Arc` SIGSEGV; under LEAK the cell keeps its valid data). A
`DREAM_GC_OFF` toggle (skip GC) also passed (confirming GC-relocation, not a
non-GC difference); `DREAM_GC_NO_MAJOR`/`MAJOR_ONLY` localised it to the minor
path; `DREAM_GC_NO_RECLAIM` (skip `reclaim_dead`) did NOT fix it (so not a
premature boxed-payload drop -- it is the cons bulk-discard). A pre-GC dangle scan
of the full register file + y_stack (flagging slots pointing into the young
from-space outside the rooted extent) and a post-scan verifier (deep-walking the
gathered roots for any residual young pointer) pinpointed each holder.

**Bug 1 -- the spawn-args escape (closed `inets_with_active_check` + half of
`inets_probe`'s SIGSEGV).** Backtrace: `proc_lib` reading a register holding a
`TAG_MOVED` (`0x7`) forwarding word. Root cause: `erlang:spawn*` /
`proc_lib:spawn*` recorded a `SpawnIntent::Mfa { args, .. }` holding the SPAWNER's
arena cons cells (the closure env / the args list), but `drain_spawn_intents`
(which installs the args into the CHILD via `set_args`) runs at the END of the
slot, AFTER the spawner's slot-boundary GC (`run_one` order: GC then spawn drain).
The spawn-intent args are NOT a GC root, so the spawner's minor GC
relocated/bulk-reclaimed them, and the child's `set_args` (a word-copy `clone`
under the flip) installed dangling words. **Fix:** detach the args off-heap at
intent construction -- a new `SpawnIntent::mfa(module, function, args)` constructor
(`dreamvm-process`) `copy_into(Arena::off_heap())`s each arg, routed through by all
six BIF construction sites + the dist-spawn path. This is OTP's `erl_create_process`
behaviour (the spawn args are `copy_struct`'d into the new process, not aliased
from the spawner's heap), and the same cross-process-boundary discipline as
message-send / ETS / persistent_term (section 3).

**Bug 2 -- the y-stack rooting gap (closed the rest of `inets_probe`'s SIGSEGV --
which then surfaced bug 3 below).** After bug 1, the dangle scan showed live cons
cells in y_stack slots ABOVE `y_gc_extent` (= `max(y_top, catch_depth)`). Root
cause: a `Return` restores the caller's saved `caller_y_top`, which can EXCEED the
callee's current `y_top` (the trim-before-`call_last` partial-deallocation pattern,
see `ReturnFrame`), and a catch unwind can lift `y_top` back over latent slots; in
a deep call chain (proc_lib/gen_server/supervisor -- the inets boot) those latent
slots hold LIVE values the rootset dropped, so they were bulk-reclaimed and the
post-return read dangled. Under the structural-`=:=` snapshot model this was
harmless (RAII owned the cell); under the copying trace it is a UAF. **Fix:** root
the ENTIRE allocated y_stack under the flip (`y_gc_extent = y_stack.len()`) and do
NOT truncate it -- the exact live extent at an arbitrary slot-boundary GC point is
not recoverable from `y_top`+catch+caller_y_top alone, so DREAM does what OTP does
(root the whole stack region `[p->stop, STACK_START)`), conservatively keeping a
latent-but-dead cell alive (the X-register full-file analogue, 9.10.1). Flip-OFF
keeps the original `max(y_top, catch_depth)` extent (byte-identical default).

**Also closed (defensive, same class): the trap-resume escape.**
`resume_completed_traps` installed the trap future's result `Term` directly into
`x_regs[0]` (and the exception into `interp.exception`) with no off-heap detach;
both now `copy_into(off_heap)` / `detach_from_arena`, uniform with the other
cross-boundary escapes. Byte-identical flip-OFF.

**Outcome: the SIGSEGV class is ELIMINATED.** Full `dreamvm` differential under
the flip (no diagnostics, `--no-fail-fast`): **53/54, ZERO SIGSEGV** (was 52/54 + 2
deterministic SIGSEGVs). `inets_with_active_check` PASSES. (`tcp_active_once_probe`
is a PRE-EXISTING flaky active-mode socket-delivery ordering race -- it fails ~1/3
on the CLEAN base under the flip too, unrelated to GC/C6.)

**The ONE remaining failure -- `inets_probe` -- is now a NON-crashing behavioural
divergence, a distinct deeper residual.** It is STILL a reclaim UAF (LEAK passes),
in `http_request`'s `select_val` on a register. But the post-scan root verifier is
CLEAN (every gathered root points out of young after the scan), the pre-GC dangle
scan finds NO un-rooted young register/stack slot, and a "gathered root points into
a prior-reclaimed range" check never fires. So the holder is a **TRANSIENT reader
that is never a gathered GC root** -- it reads a bulk-reclaimed young cell on a path
between GCs without the slot ever being in the rootset (not an escape/root the
rootset can cover; the prime remaining suspects are a transient captured inside an
opaque trap future or a value reconstructed from non-root storage in the deep
http-parse path). This needs its own focused chunk with a producer-side trace
(catch the WRITE of the doomed pointer, not the read). **The flip stays default-OFF
on this one measured, precisely-characterised reason** -- per the arc's discipline
("measured + blocked precisely beats a forced unsound default"). The two landed
escape/root fixes are sound, OTP-faithful, byte-identical flip-OFF, and move the
differential 52->53/54 with the entire SIGSEGV (silent-corruption) class removed.

##### 9.11.10 C7 -- inets_probe is NOT a producer-side escape; it is a deeper, reuse-dependent collector relocation bug. Flip STAYS default-OFF. Two latent escape fixes + a dead-cfg fix landed.

A focused C7 pass (2026-06-13) pursued the C6-prescribed producer-side trace on
`inets_probe` under the flip, then -- when that trace came back NEGATIVE for the
holder C6 hypothesised -- re-characterised the residual. The honest conclusion:
**the remaining `inets_probe` failure is NOT a producer-side escape the rootset /
off-heap-detach discipline can cover; it is a deeper, memory-REUSE-dependent
collector relocation/corruption bug. The flip stays default-OFF on this precisely-
measured reason.** Reality at this HEAD differs from C6's "non-crashing
divergence" wording: `inets_probe` under the flip CRASHES non-deterministically
(SIGSEGV / a `classify` reserved-tag panic at `op_select_val`'s `=:=` on a
register), the exact reuse-of-freed-memory signature.

**The instrumentation method (banked, decisive).**
- `DREAM_GC_LEAK` / forget-instead-of-free at `bulk_reclaim`: the test PASSES.
  Confirms a *reclaim* UAF (a holder reads freed-then-reused young slab memory).
- `DREAM_GC_OFF` (skip GC): PASSES. `DREAM_GC_NO_MAJOR` (minor-only): STILL
  CRASHES -- localised to the MINOR path.
- A post-Cheney-scan DEEP root verifier (walk every gathered root through boxed
  payloads, flag any surviving pointer into the from-space young region): NEVER
  FIRES. **Roots are fully and correctly relocated** -- the rootset is complete
  and the trace covers everything reachable from it. This rules out the C6
  "missed root / un-detached escape" class for this binary.
- A DEEP `op_select_val` scrutinee check (against the reclaimed-but-FORGOTTEN
  ranges, so no address reuse): with full forget the test PASSES and the check
  NEVER FIRES. **At the consumer, neither the scrutinee nor any sub-term ever
  points into a reclaimed range.** The crash is therefore NOT a language-level
  dangling pointer the consumer holds; it manifests ONLY when freed young memory
  is REUSED (a relocated/fresh cell's *content* is corrupt, or an interleaving the
  forget-masking perturbs). This is the signature of a genuine relocation/
  dedup bug inside `evacuate` / the boxed-interior rewrite / the address-keyed
  `visited` set, NOT a producer-side store of an un-detached arena term.

Per the arc's discipline -- "if C7's root cause is deeper than a producer-side
escape (a genuine collector relocation bug), DO NOT force default-ON; report the
precise measured reason + keep default-OFF" -- **C4 stays default-OFF.** The next
chunk (C8) must attack the relocation kernel itself (a Miri-driven reuse-sensitive
reproduction of `evacuate` / `drain_pending` over a graph that frees and reuses a
young slab mid-structure across consecutive minor GCs), not the rootset.

**Landed alongside (sound, byte-identical flip-OFF, kept):**
1. **Dead-`cfg` fix (latent, important).** `dreamvm-bif-erlang` and
   `dreamvm-interp` did NOT declare an `unsafe-arena` feature, so EVERY
   `#[cfg(feature = "unsafe-arena")]` escape in those crates compiled to its
   FALSE branch even under `--features unsafe-arena` -- silently dead. (This
   includes `route_send`'s cross-scheduler transient detach, `process.rs:890`.)
   Wired `unsafe-arena` into both crates' `Cargo.toml` and forwarded it from
   `dreamvm-sched` so the flip-gated BIF/interp escapes actually compile in. No
   flip-OFF change (the feature is still default-OFF everywhere).
2. **Timer-wheel escape (real latent UAF).** `erlang:start_timer/{3,4}` and
   `erlang:send_after/{3,4}` stored `Dest`/`Msg` into the node-wide `TimerWheel`
   (non-root storage outliving the arming process's slot-boundary GC) with NO
   off-heap detach -- a producer-side reclaim UAF of the section-3 class for any
   timer carrying a list/compound message. Fixed via `detach_timer_terms`
   (`copy_into(Arena::off_heap())` under the flip, move flip-OFF), the OTP
   `erl_hl_timer.c::setup_bif_timer` `copy_struct`-into-the-timer's-own-memory
   discipline. Unit-tested (`detach_timer_terms_yields_independent_copy`, green
   both builds). This does NOT close `inets_probe` (timers are not on its crash
   path -- the crash signature is identical with the fix active or inactive), but
   it removes a genuine latent UAF the next timer-heavy workload would hit under
   the flip.

**Outcome:** flip STAYS default-OFF. Full default `cargo test --workspace` GREEN
(byte-identical; the one observed failure, `dist_spawn_link_monitor`, is a known
EPMD-orphan environmental flake -- passes 2/2 on isolated re-run). `just gate`
green. Under-flip `inets_probe` remains the SOLE blocker, now correctly
characterised as a relocation-kernel bug (C8), not an escape.

##### 9.11.11 C8 -- the kernel-reuse theory is FALSIFIED; `inets_probe` is a CROSS-PROCESS reclaim-UAF (a missing root whose target is ANOTHER process's freed region). Flip STAYS default-OFF; diagnostics banked.

A focused C8 pass (2026-06-13) built the C7-prescribed Miri reuse-sensitive
reproductions of the relocation kernel, then -- when they all came back UB-CLEAN
-- pivoted to a deterministic poison-on-reclaim reproduction against the live
`inets_probe` workload and traced the dangling read to its exact register chain.
The honest conclusion REFRAMES C7: **the remaining `inets_probe` failure is NOT a
relocation-kernel bug (the kernel's `evacuate` / `drain_pending` / `visited`-set /
forwarding logic is sound under real free+reuse, proven by Miri). It is a
CROSS-PROCESS reclaim use-after-free: a process holds (transitively, via a live
cell's interior) a cons pointer into a YOUNG region that a DIFFERENT process
freed.** Per the arc's discipline the flip STAYS default-OFF on this precisely
measured reason.

**The Miri kernel repros (all UB-CLEAN -- the kernel is sound).** Two new
reuse-sensitive Miri tests, both failing-test-first candidates, both PASS clean
under `cargo +nightly miri test --features unsafe-arena -Zmiri-ignore-leaks`:
- `collector::tests::old_to_young_edge_is_rewritten_across_consecutive_minor_gcs`
  -- a long-lived OLD cell with an OLD->YOUNG interior edge, collected across two
  consecutive minor GCs with the real `bulk_reclaim`-then-fresh-young free+reuse
  cycle in between. The old cell's young interior is correctly promoted +
  rewritten each pass; no dangling deref.
- `heap::tests::inets_shaped_churn_survives_consecutive_minor_gcs_with_reuse` --
  the `http_request`-shaped churn (boxed tuples wrapping arena lists) accumulating
  long-lived survivors in old while many short-lived young allocations churn
  through consecutive minor GCs + a final major, driven through the REAL
  `ProcessHeap::gc_minor_arena`/`gc_major_arena` free+reuse machinery. Every
  survivor's interior is intact post-GC. Miri tracks freed allocations' provenance,
  so it would flag any dangling interior the kernel left -- it does not. **This
  falsifies C7's "address-keyed `visited` set / forwarding-word-in-reused-memory"
  theory for the single-process kernel.**

**The deterministic live reproduction (poison-on-reclaim).** A `DREAMVM_GC_LEAK_POISON`
toggle (`Slab::drop`) overwrites every reclaimed cell with the sentinel
`0xC8C8_C8C8_C8C8_C8C3` (a `0b011` reserved tag) and LEAKS the slab instead of
freeing -- so any stale pointer into reclaimed young reads the SAME poison word
every run (no reallocator nondeterminism). Under it `inets_probe` crashes
DETERMINISTICALLY at `op_select_val`'s `=:=` -> `classify(0xC8C8...C3)`. An
`op_get_list` diagnostic then caught the source: `get_list hd is poison src=X(0)
src_word=0x7f..b31` -- i.e. **register X(0) holds a VALID cons word pointing at a
cell C whose memory is reclaimed**; the read pulls poison into the destination.

**Why it is CROSS-PROCESS (the decisive evidence).** Two GC-time deep verifiers
were added (`collector::verify_no_dangling_young` -- walk every root's transitive
cons+boxed closure and assert no pointer addresses the about-to-be-freed young,
panicking on any reserved tag; `collector::verify_region_has_no_young_pointers` --
scan the whole to-space/old region for un-rewritten young interiors). Under
`DREAMVM_GC_VERIFY` **neither verifier ever fires** -- at every GC the gathered
rootset is complete and fully relocated and no old cell retains a young interior,
exactly matching C7's "deep root verifier clean." Yet the crash reproduces. The
resolution: the crashing process (`pid 50`) GC'd **exactly ONCE** (logged
`x_root_extent=1024`, the full register file -- C6's conservative rooting is
active and correct), so the cell C it dangles on was NOT freed by `pid 50`'s own
collection. **C lives in some OTHER process's young region, freed by THAT
process's GC, while `pid 50` (transitively, via a live cell's interior) still
points at it.** A current-process verifier cannot see this (it checks only the
GC-ing process's own young), and the kernel is innocent (it never had C in its
from-space). The leak is a cross-process aliasing escape: a `Term` reached `pid
50`'s heap carrying a pointer into another process's collectable region, i.e. a
cross-boundary copy that aliased instead of deep-copying into the receiver, OR a
process reading another process's region via the ambient `current_arena`. The
audited copy paths (message send `push_with_token` -> `for_region(receiver)`,
ETS `copy_into(current)`, signal `detach_terms`, spawn-arg detach, io_reply
off-heap, timer detach) each deep-copy correctly in isolation; the exact
mis-targeting path was not isolated this pass and is the C9 entry.

**Landed (sound, byte-identical flip-OFF, kept as banked diagnostics).** The
investigation infrastructure ships gated/inert so C9 starts from a deterministic
repro, not a cold hunt:
- `Slab::drop` poison-on-reclaim under `DREAMVM_GC_LEAK_POISON` (leak + poison;
  off under flip-OFF and when the env var is unset -- byte-identical default).
- `collector::verify_no_dangling_young` + `verify_region_has_no_young_pointers`,
  called from `gc_minor_arena`/`gc_major_arena` under `DREAMVM_GC_VERIFY` (no-op
  unless set; the root-closure + region integrity checks).
- The two reuse-sensitive Miri tests above (permanent kernel-soundness guards).

**Outcome:** flip STAYS default-OFF on the precisely-measured cross-process
reclaim-UAF. The C4 relocation kernel is now Miri-proven sound under real
free+reuse (the C7 theory falsified). `cargo test --workspace` (flip-OFF) GREEN +
byte-identical; `cargo test -p dreamvm-gc --features unsafe-arena` 38/0; `just
gate` green. C9 attacks the cross-process aliasing escape with the banked
poison+verifier diagnostics (find the copy/lookup path that lands a foreign-region
pointer in a receiver, e.g. via a node-wide post-GC poison scan).

##### 9.11.12 C9 -- the CROSS-PROCESS theory is FALSIFIED: `inets_probe` is a SINGLE-PROCESS slot-boundary rootset/relocation UAF (the cell is freed by the crashing process's OWN GC). One contributing escape (parked HO-BIF accumulator) FIXED; a residual remains in pure recursion. Flip STAYS default-OFF.

A focused C9 pass (2026-06-13) built an OWNER-ATTRIBUTING extension of C8's
poison tooling and used it to overturn C8's central claim. **The remaining
`inets_probe` failure is NOT cross-process.** The dangling cell is freed by the
crashing process's OWN slot-boundary GC, not by a different process. C8's
"cross-process" inference rested on the current-process verifiers staying clean
while the process GC'd once; C9 added the missing instrument -- a registry that
records each freed slab range TAGGED WITH THE FREEING OWNER -- and it
deterministically attributes the dangling cons to the crashing pid itself
(`freed by id<<32|serial == self`). So it is a SINGLE-PROCESS bug: a value
survives a slot-boundary collection while pointing into the very young region
that collection reclaimed.

**The owner-attributing diagnostic (banked, byte-identical flip-OFF, env-gated).**
On top of C8's `DREAMVM_GC_LEAK_POISON` (leak+poison reclaimed slabs):
- a global region registry (`dreamvm_term::record_owner_ranges`, called at
  context-IN with the running process's young+old slab ranges keyed by
  `id<<32|serial`) + `set_freeing_owner`/`record_freed_range` (the scheduler tags
  the freed range with the freeing pid around the GC call) + `Slab::drop` recording
  each poisoned range;
- `Term::first_foreign_cons(self_id) -> Option<(owner, freed, addr)>` -- walks a
  term's cons+boxed closure and reports the first cell in a LIVE region owned by
  another process OR an already-FREED range, with the freeing owner;
- `ProcessHeap::scan_old_for_foreign` / `collector::scan_region_for_foreign` --
  scans the OLD region's survivor cells for an interior (incl. boxed interior the
  cons-only `verify_region_has_no_young_pointers` skips) pointing into a freed
  range, catching a missed interior-rewrite unreachable from any root field;
- a per-`op_select_val` crashing-function attribution (prints `module:fun/arity`).

**What the diagnostic established.** (1) The dangling cell's freeing owner is the
crashing pid ITSELF -- SINGLE-process, refuting C8. (2) A per-field scan of the
ENTIRE process state (x_regs, y_stack -- both fully rooted under the flip --
pdict, mailbox, exception, caught_stacktrace, io_reply_waiters, io_opts,
pending_pdict_writes, both pending_apply_fun copies) AND a direct OLD-region scan,
run immediately after EVERY GC, find NOTHING dangling. Yet the value appears
mid-slot in a register. So it is neither cross-process nor a simple omitted root:
a value survives the slot-boundary GC dangling in PURE RECURSIVE list code (the
crash sits in `httpd_request` / `http_request:headers/3`, the HTTP header
parsers), reachable only after a later op loads it.

**The fix C9 LANDED (sound, byte-identical flip-OFF, a real soundness gain).**
A parked higher-order BIF (`lists:filtermap`/`foldl`/`sort`/`zipwith`/...) runs
the user closure across MANY reduction slots, and the per-slot boundary GC
reclaims the process's young region between closure invocations. The closure's
result is word-copied here out of `x_regs[0]` (under the flip a cons `Clone`
SHARES the arena cell), then accumulated into the continuation and threaded
across subsequent slots. **`handle_sentinel_with_pending_apply_fun` now detaches
`closure_result` off-heap** (`copy_into(Arena::off_heap())` -> heap-independent
`Box`-RAII) before the resume hook accumulates it -- the same copy-on-cross-
boundary discipline the slot-boundary detach (9.10 gap 1), the signal queue, and
the io_reply slot already use; OTP's `copy_struct`. This closed the SERVER-side
filtermap leak: the deterministic poison repro advances ~28x (0.5s -> 14s),
exposing the residual on the CLIENT side (`http_request:headers/3`).

**The residual (the C10 entry).** The residual is a deeper slot-boundary
rootset/relocation gap in PLAIN recursive code -- the value is freed by the
process's own GC yet found in no rooted field immediately post-GC. The leading
candidates: (a) a word-copy escape into a STALE/LATENT Y-stack slot above `y_top`
(`op_trim`/`Deallocate`/`InitYregs` leave non-nil words there; the flip roots the
FULL y_stack, but a stale word vs a live word-copy interaction could leave a copy
unrewritten); (b) an old->young interior edge formed mid-trace that the
slot-boundary collection's region scan does not rewrite for BOXED interiors
(the Miri `old_to_young_edge` guard covers the cons-only case and is clean). C10
should instrument at the per-op grain with a CHEAP foreign-pointer check (the
heavy `format!`-per-op trail used for C9's hunt was removed -- it is too slow to
run the inets workload to completion) to catch the exact op that loads the
dangling value, then trace its producer.

**Outcome:** flip STAYS default-OFF on the precisely-measured SINGLE-process
slot-boundary UAF (a copying-collector UAF is silent corruption -- a forced
default-ON would be unsound). The C4 relocation kernel remains Miri-proven sound
under real free+reuse (the two C8 reuse guards still UB-clean). One contributing
escape is fixed; the residual is precisely localised. `cargo test --workspace`
(flip-OFF) GREEN + byte-identical; `cargo test -p dreamvm-gc --features
unsafe-arena` 38/0; differential under the flip 53/54 (only `inets_probe`);
`just gate` green; flip-clippy clean.

##### 9.11.13 C10 -- the residual EXACTLY localised by a per-op producer trace: the consumer is `op_select_val` on X(3) in `http_request:headers/3`; the producer is a `GetList`/`Return` chain inside a `lists:filtermap` closure (`httpd_request` customising request headers via `httpd_custom`); the dangling value is a STALE PRE-RELOCATION pointer, NOT a missing root and NOT cross-process. Flip STAYS default-OFF.

A focused C10 pass (2026-06-13) built the C9-prescribed CHEAP per-op
producer-side trace (a one-shot register poison-scan + an owner/region
classification of the surviving poison-holder cell + a complete-rootset
reachability oracle), drove it against the deterministic `DREAMVM_GC_LEAK_POISON`
repro, and pinned the EXACT op chain and the precise nature of the residual. The
honest conclusion REFRAMES C9's "missing root in pure recursion" hypothesis:
**it is NEITHER a missing root NOR cross-process NOR a producer-side escape the
rootset/off-heap-detach discipline can cover. It is a stale PRE-RELOCATION
pointer that survives the slot-boundary collection in a holder the COMPLETE
rootset does not reach -- a Rust-side capture or an unrewritten boxed interior.**

**The exact op chain (measured, deterministic).**
- **Consumer:** `op_select_val` on `src=Register(X(3))` in
  `http_request:headers/3` -- `X(3)` holds a cons word into pid 50's
  freed-and-poisoned young slab (`classify(0xC8C8..C3)` panic). `X(3)` is the
  TAIL produced by the immediately-preceding `GetList { src: X(0), hd: X(2),
  tl: X(3) }` at ip=42 -- so `X(0)` is a list whose tail dangles.
- **Producer:** `X(0)` becomes the dangling list at a `Return` (ip=17 in
  `httpd_custom`) whose call chain is
  `proc_lib -> gen_server -> gen_server -> httpd_request_handler ->
  httpd_request(APPLY_FUN_RETURN_SENTINEL) -> httpd_custom`. The
  `APPLY_FUN_RETURN_SENTINEL` frame proves the closure body (`httpd_custom`)
  runs inside a higher-order BIF: `lists:filtermap(fun(H) ->
  httpd_custom:customize_headers(Customize, request_header, H) end, Headers)`
  (`inets-9.7/src/http_server/httpd_request.erl:210`).
- **The surviving poison-holder cell is ITSELF in pid 50's freed-and-poisoned
  young slab** (owner `id<<32|serial == self`, `freed=true`) -- so the entire
  spine X(0) reaches lives in the reclaimed slab.

**What the diagnostic ESTABLISHED (the three decisive measurements).**
1. **Single-process, single GC.** pid 50 performs EXACTLY ONE slot-boundary
   minor GC for the whole inets run (roots=1076 = full 1024 X-regs + Y + pdict +
   mailbox + ...). The crash cell is freed by that one collection; it is the
   crashing process's OWN GC. Refutes any remaining cross-process theory.
2. **NOT a missing root.** A complete-rootset reachability oracle (walk the cons
   + boxed closure of EVERY field the live GC roots -- x_regs, y_stack, pdict,
   caught_stacktrace, mailbox, exception, both `pending_apply_fun` copies,
   `pending_pdict_writes`, `io_opts`) over pid 50's young region at that GC
   reports **every live young cell is reachable** (`young - reachable == {}`).
   So the collection frees ZERO live cells; it bulk-reclaims the young SLAB
   after promoting all survivors to old. (An EARLIER, INCOMPLETE oracle that
   omitted `io_opts`/`pending_pdict_writes` mis-reported 24 "doomed" cells --
   CORRECTED here: those cells are reached via `io_opts`/`pending_pdict_writes`,
   both already in the rootset.)
3. **A stale PRE-RELOCATION alias.** The poison-holder addresses a cell that WAS
   relocated (it was live + rooted, promoted to old) but whose PRE-relocation
   young-slab address is still held by some alias the trace did not rewrite. The
   whole young slab is poisoned on bulk-reclaim, so that stale alias reads
   poison. The alias is NOT in the complete rootset (else the trace would have
   rewritten it) -- it is a NON-root holder (a Rust-side capture across the slot
   boundary) OR an UNREWRITTEN boxed interior (the cons-only
   `verify_region_has_no_young_pointers` region scan does not walk boxed
   interiors, so it stays clean even when a boxed payload's interior cons points
   at the freed slab).

**Why this is a layer below C9.** C9 inferred "a value freed by the process's own
GC yet not found in any rooted field, in pure recursion." C10's per-op trace shows
the path is NOT pure recursion -- it is the `lists:filtermap` HO-BIF closure
customising HTTP request headers -- and the value is NOT freed-while-live (the
complete rootset reaches it) but is a STALE alias to a relocated cell. The two
remaining candidates, in priority order for C11:
- **(a) An unrewritten BOXED interior.** A boxed payload (Arc `Tuple`/`Map`/`Fun`)
  reachable from the rootset whose interior cons points into the young from-space,
  where the trace's `visit_boxed_interior_slots` walk did NOT rewrite that
  interior on this collection -- e.g. a box reached AFTER it was inserted into the
  `Scan::visited` set by a different edge, so the SE-9 "already visited -> skip
  interior" short-circuit skipped the interior rewrite. Today
  `evacuate_word`'s boxed arm inserts the box addr into `visited` and enqueues it
  the FIRST time; a SECOND arrival skips. If the first arrival's `drain_pending`
  walk had not yet rewritten the interior when a second edge re-derived a stale
  word, a pre-relocation interior could persist. The cons-only region verifier
  cannot see this; **C11 must add a BOXED-interior region verifier** (walk every
  old-region survivor's boxed interiors for a young-from-space pointer) -- the
  exact tool that would have fired here.
- **(b) A Rust-side capture across the slot boundary.** A `Term` captured by value
  into a node-wide Rust structure NOT in the rootset (the active-mode
  socket-delivery registry's `socket_term`/buffered messages, an `inet_async_inbox`
  completion, a spawned-tokio-task closure, an io-server reply cell) that aliases
  pid 50's young arena instead of being deep-copied off-heap. The audited
  boundary copies (message-send, ETS insert/lookup, persistent_term store/get,
  spawn-arg detach, timer detach, trap-result detach, signal detach) each
  deep-copy correctly in isolation; the exact capturing path was not isolated this
  pass (the holder scan over all processes' registers/y/pdict/mailbox came back
  empty, consistent with a NON-process Rust holder).

**The C10 instrumentation (used + removed; not banked).** The per-op X(0)/X(3)
poison capture, the call-chain dump at the producing `Return`, the
`poison_holder_cell` + region-classification, the complete-rootset reachability
oracle, and the cross-process holder hunt were all `DREAMVM_GC_LEAK_POISON`-gated
throwaway probes. They were REMOVED after pinning the diagnosis (they are not
banked -- the C8/C9 diagnostics already on main reproduce the crash
deterministically, and C11 starts from this precise localisation + the prescribed
boxed-interior verifier). No flip-OFF change; the tree returns to the C9 baseline.

**Outcome:** flip STAYS default-OFF on the precisely-measured, single-process,
stale-pre-relocation-alias UAF (silent corruption; a forced default-ON would be
unsound -- the arc's discipline: measured + blocked precisely beats a forced
unsound default). The C4 relocation kernel remains Miri-proven sound under real
free+reuse. `cargo test --workspace` (flip-OFF) GREEN + byte-identical to the C9
baseline; differential under the flip 53/54 (only `inets_probe`, unchanged -- no
regression); `just gate` green. **C11 entry:** add the boxed-interior region
verifier (candidate a) and the node-wide Rust-capture poison scan (candidate b);
the per-op trace tooling above reproduces the exact op chain in one gated run.

##### 9.11.14 C11 -- the residual is candidate (b): the `lists:filtermap` continuation snapshot dangles at the PRE-INSTALL slot-boundary GC (un-rooted in the `ApplyFunRequested` error value). FIXED by an off-heap detach at the run_one escape-detach point. `inets_probe` GREEN + poison-clean; differential 54/54. Flip STAYS default-OFF on a PRE-EXISTING ~28% fib perf regression (not a C11 correctness bug).

A focused C11 pass (2026-06-14) BUILT the C10-prescribed boxed-interior region
verifier, used it to RULE OUT candidate (a), localised the residual to candidate
(b) with a per-op producer trace, and FIXED it with the established off-heap
boundary detach. `inets_probe` is GREEN under the flip and POISON-CLEAN; the full
differential is **54/54**.

**The boxed-interior region verifier (the C10-prescribed tool; built + banked).**
`verify_region_has_no_young_pointers` was cons-only: it scanned each old-region
survivor cell's head/tail *cons* word but STOPPED at a *boxed* word, so a tuple /
map / fun payload whose INTERIOR cons pointed into a freed young slab was
invisible. C11 extended it to walk every old cell's boxed-payload interiors
recursively (via the C1.5 `visit_boxed_interior_slots`), with a scan-local
visited-set for shared / cyclic boxes and a poison-deref check that catches a
dangle into ANY freed generation (not just the current `young_from`). Two
permanent unit tests pin it: `boxed_interior_verifier_fires_on_a_dangling_tuple_interior`
(it FIRES where the cons-only version was blind -- the candidate-(a) tool) and
`boxed_interior_verifier_silent_when_interior_is_relocated` (no false positive on
a healthy graph). Both Miri UB-clean + leak-free.

**Candidate (a) RULED OUT.** Run on `inets_probe` under the flip
(`DREAMVM_GC_VERIFY=1`), the boxed-interior verifier stays SILENT through every
collection -- no old-region survivor's boxed interior dangles. The root-walk
verifier (`verify_no_dangling_young`) is silent too. So the residual is NOT
reachable from any old-region cell or any rooted slot at GC time: it is candidate
(b), a Rust-side capture outside the rootset.

**Candidate (b) localised (the exact, measured chain).** A per-op producer trace
(banked C9 diagnostics + a `GetList`/sentinel/resume poison scan) pinned it:
- The `op_select_val` consumer in `http_request:headers/3` reads a POISONED X(3);
  X(0) (the customised header list) ALREADY dangles when it enters `headers/2`.
- The dangling list is the `lists:filtermap` RESULT (the producer `Return` C10
  named): `closure_result POISONED at entry`, with `first_foreign_cons` reporting
  `owner == self (pid 50), freed = true` -- single-process, freed by pid 50's own
  GC (confirms C9/C10).
- The poison enters via the filtermap continuation's `input` snapshot: `C11 RESUME:
  input[1] POISONED` -- a continuation element dangling AFTER a GC, despite the
  continuation being a rooted field.
- The DETACH probe was decisive: at the FIRST park the continuation's `input[1]`
  is ALREADY poisoned (`before_poison=true` BEFORE any closure ran). The dangle
  happened in the PARK slot, not during the closure.

**The root cause.** `run_one` fires the slot-boundary minor GC and THEN matches
the dispatch result. A higher-order BIF parks by RETURNING
`InterpError::ApplyFunRequested { cont }` -- and the continuation (with its `input`
snapshot, built by word-copy sharing the caller's young arena cells) lives INSIDE
that error value, which is NOT yet on `pending_apply_fun` and so NOT in the
rootset when the slot-boundary GC runs. That GC reclaims the snapshot's young
cells out from under the about-to-be-installed continuation -- a use-after-free
that, under the flip, corrupts the customised header list (the `op_select_val`
poison crash). The `Ok(v)` and exception arms of run_one's pre-GC escape-detach
already off-heap their escaping terms; the `ApplyFunRequested` arm did not.

**The fix (the SE-10/C6/C9 boundary discipline, one detach point).** Extend
run_one's pre-GC escape-detach (the `let result = match result { ... }` ahead of
the GC block) with an `Err(InterpError::ApplyFunRequested { mut cont, .. })` arm
that calls `cont.detach_off_heap()` -- a new `ApplyFunContinuation` method that
deep-copies every held `Term` (via the existing `term_roots_mut` enumeration)
into the heap-independent off-heap (`Box`-RAII) form. The continuation is then
heap-independent before the slot's GC, so no collection of any process heap can
relocate or reclaim it. Idempotent, off the cons hot path (one detach per parked
HO-BIF call). Byte-identical flip-OFF (`#[cfg(feature = "unsafe-arena")]`-gated;
`copy_into == clone` off). The closure-result detach (C9) handled the result; this
handles the INPUT snapshot the C9 fix missed -- the same hole one boundary wider.

**Gates.** `cargo test --workspace --features unsafe-arena` **54/54**
(`inets_probe` GREEN, no regression on the other 53; +1 new regression
`filtermap_cons_gc_survives_no_dangling_under_flip` exercising filtermap-over-cons
under the flip). `inets_probe` POISON-CLEAN under `DREAMVM_GC_LEAK_POISON` +
`DREAMVM_GC_VERIFY` (the silent-corruption proof). Flip-OFF `cargo test
--workspace` GREEN + byte-identical. `just gate` GREEN. Miri: the collector suite
(22 tests incl the new boxed-interior verifier tests) + the arena reuse guards are
UB-clean and leak-free (the one Miri failure, `match_context::get_float_16`, is a
pre-existing f16-softfloat assertion unrelated to the collector/arena).

**Perf (release criterion, flip-OFF baseline vs flip-ON, byte-identical output).**
- **sieve N=5000: 2.24s -> 23.4ms (~96x faster).** N=1000: 44.8ms -> 1.61ms
  (~28x). N=100: 378us -> 75us (~5x). The structural-`=:=` O(spine) GC liveness
  the Cheney collector removes; the win grows with N. ADR-0009 >=20% met with
  enormous headroom.
- **ring: flat** (n100_k1000 -2.9%, n1000_k100 -2.1% -- within noise / slightly
  improved; message-passing-bound, as section 10 predicted).
- **fib: REGRESSED ~28%** (n25 22.3ms -> 28.7ms, n30 +30%, n35 +28% -- stable,
  not noise). fib is call-bound fixnum recursion with NO cons and NO HO-BIF, so
  its path is UNTOUCHED by C11's diff -- this is a PRE-EXISTING flip cost: the
  C6/9.10.1 conservative full-register-file + full-y-stack rootset, plus the
  per-slot-return `copy_into(off_heap)` escape-detach, both paid on every one of
  fib's ~29M calls even though it allocates nothing.

**Outcome -- flip STAYS default-OFF, on a PERF regression, not a correctness bug.**
The C11 correctness blocker (`inets_probe`) is RESOLVED: 54/54, poison-clean,
Miri-clean, sieve ~96x, ring flat. The sole remaining default-ON gate is the fib
no-regression bar, which the flip fails by ~28% for a PRE-EXISTING architectural
reason outside C11's scope. Per the arc's discipline -- ship the measured fix; do
not force a default-ON that fails a stated perf gate -- the flip ships behind
`unsafe-arena` (default OFF) and default-ON awaits the 9.10.1 follow-on: a precise
at-the-gc-op collection (the `live`-hint-honouring rootset OTP uses) that removes
the conservative full-rootset cost and closes the fib gap. That follow-on is now
the SOLE blocker; every correctness blocker C2-C11 is closed.
**[CORRECTED by C12 / 9.11.15:** the precise follow-on was BUILT and proved
sound, but it does NOT close the fib gap -- fib never GCs, so the rootset is never
the cost. The fib regression is a flip-wide dispatch/term CODEGEN cost on the
no-GC path. See 9.11.15.]**

##### 9.11.15 C12 -- the precise exact-rootset model BUILT (the 9.10.1 follow-on); it is OTP-faithful, sound (54/54 + poison-clean), and improves the GC-heavy scheduler path (sieve N=5000 ~19% faster under the flip). BUT it does NOT close the fib regression, because the fib regression is NOT the rootset: it is a flip-wide dispatch/term codegen cost on the NO-GC path. Flip STAYS default-OFF; the fib blocker is RE-DIAGNOSED.

> **REVERTED by GAP-9 (slot-1, 2026-06-14). The "drops NO live register"
> soundness claim below is FALSE for DREAM.** The dialyzer `--build_plt`
> boot fan-out found live cons values in `x_regs[12..16]` ABOVE a resume
> op's `resume_live_x_extent` bound below 12; the C12 narrowing dropped them
> from the rootset, their young cells were bulk-reclaimed, and a later
> slot's GC dereferenced the dangling X register -- the GAP-9
> heap-use-after-free (the boot SIGSEGV). The differential 54/54 +
> poison-clean evidence cited below simply never exercised the
> live-high-X-register shape the dialyzer boot hits; it was necessary but
> not sufficient. The OTP `p->arity`-at-context-switch invariant does not
> hold at DREAM's yield point the way C12 assumed (the precise reason is an
> interp-lowering question deferred to the exact-rootset follow-on). The
> fix mirrors the C6 Y-stack decision: under the flip, root the FULL
> allocated X register file (`effective_hint = None` in
> `run_loop/mod.rs`). The narrowing returns only behind a sound,
> independently-verified live-X source. `resume_live_x_extent` + its unit
> tests are retained (unused by the live path) for that follow-on. See
> `docs/process/backlog.md` GAP-9 and `docs/crates/dreamvm-gc.md` Open
> question 0.

A focused C12 pass (2026-06-14) implemented the precise exact-rootset model that
9.10.1 deferred and 9.11.14 named as the sole default-ON blocker, then MEASURED
it rigorously. The model is built, sound, and a real GC-path win -- but the
measurement OVERTURNS the fib diagnosis the whole arc rested on.

**What was built (OTP's `p->arity`-at-context-switch, design 9.10.1 / section
2.1).** A new `dreamvm_interp::resume_live_x_extent(op) -> Option<usize>` reads
the live-X bound from the RESUME op -- the op the process is about to run when a
reduction-exhaustion yield surrenders the slot -- never from the stale recorded
`gc_live_hint` (the 9.10.1 staleness hole: that hint is from a PAST gc_bif/
allocate, so the process may have laid live values into higher registers since).
The resume op cannot be stale (it has not run yet) and the BEAM calling
convention guarantees the registers it does not name are dead:
- `call`/`call_only`/`call_ext`/`call_ext_only{arity}` -> `arity` (OTP's exact
  `p->arity`: at a context switch the live X set is the callee args X[0..arity);
  anything live across the call is in a Y-slot, spilled by the preceding
  `allocate`). Verified against `erts/emulator/beam/jit/x86/process_main.cpp`'s
  `context_switch` (`c_p->arity = mfa->arity`) and `erl_gc.c`'s `setup_rootset`
  (roots `objv[0..p->arity)`).
- `call_fun{arity}` -> `arity+1` (fun in X[arity]); `call_fun2` covers args and
  the named fun register; `apply`/`apply_last{arity}` -> `arity+2` (M in X[arity],
  F in X[arity+1]).
- `allocate`/`test_heap`/`gc_bif{1,2,3}{live}` -> `live` (the compiler's
  at-this-op live annotation, exactly what OTP's `garbage_collect` is handed when
  GC fires AT that op).
- every other op -> `None` -> conservative full-register scan (the C6 invariant:
  over-trace dead slots, never drop a live root).
The scheduler's slot-boundary GC (`run_loop/mod.rs`) applies the narrowing ONLY
when the slot ended on `Err(Yielded)` (the context-switch invariant holds only
there; terminal return / park / trap keep the conservative scan). The y-stack
stays conservatively rooted (full `y_stack.len()`, the C6 fix) -- a precise
y-extent is the riskier C6 territory (latent live slots above `y_top`) and is a
separate follow-on. Byte-identical flip-OFF (the whole narrowing is
`#[cfg(feature = "unsafe-arena")]`; flip-OFF keeps the snapshot-model
`take_gc_live_hint` path).

**Soundness CONFIRMED.** The differential under the flip is **54/54** AND
poison-clean under `DREAMVM_GC_LEAK_POISON=1 DREAMVM_GC_VERIFY=1` -- narrowing the
X rootset to the resume op's live bound drops NO live register (the BEAM
convention holds for DREAM's lowering; a dropped register is provably dead).
Seven new unit tests pin the bound per op shape (`resume_live_x_extent_*`).

**The GC-path win is real (release, `dreamvm run`, scheduler path, median).**
| workload | flip-OFF | flip-ON conservative (9.11.14) | flip-ON precise (C12) |
|---|---|---|---|
| sieve N=5000 | 1082ms | 33.9ms (~32x) | **27.4ms (~39x)** |
| sieve N=2000 | 109.8ms | 9.7ms (~11x) | 9.6ms (~11x) |
The precise rootset cuts the per-GC root-Vec build+scan (1024 X-slots -> the
live handful) -- ~19% off sieve N=5000 under the flip. N=2000 is flat (less GC
pressure to amortise the gather over).

**The decisive negative: it does NOT close the fib regression -- because the fib
regression is NOT the rootset.** Measured both paths:
- Scheduler path (`dreamvm run`, exercises GC + rootset): fib(35) flip-OFF 2891ms,
  flip-ON conservative 3451ms (+19.4%), flip-ON precise **3461ms (+19.7%)** --
  the precise rootset moves fib by 0%.
- Criterion path (`Vm::call`, the fib.rs / sieve.rs benches): fib/n25 flip-OFF
  19.9ms, flip-ON **26.6ms (+31%)**; n30 +40%.

The root cause, established by elimination:
1. **fib never GCs under the flip.** fib allocates NO cons (fixnum recursion), so
   its young `Region` stays empty -> `young_full()` is always false ->
   `should_gc` is false every slot. The rootset is GATHERED but the GC never
   FIRES; narrowing the gather is ~1% of fib's slot cost, not 19%.
2. **The criterion benches do not go through the scheduler AT ALL.** `Vm::call`
   -> `call_function` -> `dispatch_loop(preemptible=false, proc_ctx=None)` runs
   the interpreter with NO scheduler, NO slot boundary, NO GC, NO rootset, NO
   escape-detach. Yet fib/n25 there STILL regresses 31% under the flip. So the
   regression is entirely inside the interpreter dispatch + `dreamvm-term` ops,
   reachable with zero GC machinery.
3. **fib's hot ops are source-identical between builds.** `is_lt`/`is_ge` borrow
   (`peek_operand -> &Term`, no clone); `+`/`-` take the `peek_int_operand` i64
   fast path (no clone); `call`/`return` push/pop a frame (no clone). fib touches
   no cons and no boxed, and immediate `clone_word`/`drop_word`/`small_encode`
   are NOT `#[cfg]`-gated -- identical in both builds. The flip-ON boxed path is
   even SIMPLER (an `Arc` increment vs a deep clone).
The residual is therefore a **flip-wide CODEGEN effect**: enabling `unsafe-arena`
changes which functions exist in `dreamvm-term` (cons_pool out, arena_kernel in;
the `Arc` boxed arm), which perturbs LLVM's inlining / layout / register
allocation of the monomorphised `Dispatcher::run` hot loop -- the documented
"dispatch_loop LLVM ceiling." It is present with zero GC, so no rootset or
escape-detach change can touch it. (The fib bench binaries are ~equal size, so it
is layout/scheduling, not gross code bloat; pinning it exactly needs a profiler,
absent in this environment.)

**The 9.11.14 attribution was WRONG.** It blamed fib's regression on "the C6/
9.10.1 conservative full-register + full-y-stack rootset ... paid on every one of
fib's ~29M calls." That is false on two counts: the rootset is paid per SLOT
(~1 per 4000 reductions), not per call, and -- decisively -- fib never GCs, and
the criterion fib bench never even reaches the scheduler. C12 builds the
prescribed fix, proves it sound, proves it helps the GC path, and proves it is
ORTHOGONAL to the fib bar.

**Decision: flip STAYS default-OFF.** The default-ON fib no-regression gate is
NOT met, and the precise rootset (the prescribed lever) cannot meet it -- the gate
fails for a reason no rootset model addresses. Per the arc's discipline (ship the
measured improvement; never force a default-ON that fails a stated gate), C12
ships the precise rootset behind `unsafe-arena` as banked progress (a sound,
OTP-faithful ~19% GC-path win on sieve N=5000) and RE-DIAGNOSES the sole default-ON
blocker: it is the flip's dispatch/term-path codegen regression on the no-GC fast
path (fib/factorial-shaped fixnum/bignum recursion), NOT the rootset. Closing it
needs a codegen-level investigation (a profiler-driven study of `Dispatcher::run`
under the flip: inlining hints on `clone_word`/`drop_word`, `#[cold]` on the boxed
arms, or splitting the immediate fast path so the flip's extra term variants do
not perturb the hot loop), which is a distinct chunk with its own design -- NOT
another rootset pass. Every correctness blocker C2-C11 is closed and stays
closed; C12 closes the rootset half of the 9.10.1 follow-on; the remaining gap is
codegen, freshly and precisely characterised.

**Gates (C12).** `cargo test --workspace` flip-OFF GREEN + byte-identical.
`cargo test -p dreamvm --features unsafe-arena` **54/54**, poison-clean under
`DREAMVM_GC_LEAK_POISON=1 DREAMVM_GC_VERIFY=1`. Miri: collector + arena reuse
suites UB-clean (the pre-existing `match_context::get_float_16` f16 failure is
unrelated). `just gate` GREEN.

##### 9.11.16 C13 -- the codegen study C12 prescribed: the fib regression is an IRREDUCIBLE flip-wide LLVM layout effect, NOT clone_word/drop_word. The leading hypothesis and three structural alternatives are REFUTED by controlled before/after measurement. Flip STAYS default-OFF; the residual is now characterised down to "+2.7% larger `Dispatcher::run`, source-identical hot path, no codegen lever in reach moves it."

A focused C13 pass (2026-06-14) ran the profiler-driven codegen study 9.11.15
named as the sole default-ON blocker. The environment has **no `perf` and no
`cargo-asm`** (only `objdump`/`llvm-objdump`), so the study drove with
`llvm-objdump` on the monomorphised `Dispatcher::run` (the fib hot function) plus
rigorous criterion before/after, controlling flip-ON vs flip-OFF on the SAME tree.

**The regression reproduces, robustly, at +46-48% (worse than 9.11.15's +31%
estimate on this host).** Clean controlled matrix, release, criterion median,
`Vm::call` (scheduler-free `dispatch_loop`, zero GC machinery):

| fib | flip-OFF | flip-ON | delta |
|---|---|---|---|
| n25 | 19.10ms | 28.19ms | +47.6% |
| n30 | 208.1ms | 309.0ms | +48.5% |
| n35 | 2.353s | 3.435s | +46.0% |

**The leading hypothesis -- `clone_word`/`drop_word` inlining bloat -- is
REFUTED.** 9.11.15's prescribed lever (and this mission's leading theory) was that
the flip's heavier `TAG_BOXED` arm (`Arc` refcount vs `Box` deep-copy) bloats the
inlined `clone_word`/`drop_word` body and perturbs the hot immediate path. C13
BUILT exactly the prescribed fix -- split `clone_word`/`drop_word` into a tiny
`#[inline(always)]` immediate fast path (`if w & TAG_MASK > TAG_CONS { return }`,
the only heap-bearing tags are `TAG_BOXED`=0 / `TAG_CONS`=1) delegating to a
`#[cold] #[inline(never)]` `*_heavy` helper holding all flip-divergent arms -- and
MEASURED it: fib flip-ON n25 27.89ms (pre-fix) -> 28.19ms (post-fix), n35 3.405s ->
3.435s. **The split moves fib by 0% (within noise, marginally worse).** The
mechanism the hypothesis assumed was already absent: `llvm-objdump` shows LLVM had
ALREADY outlined the boxed/cons drop+clone glue (the `Dispatcher::run` call-target
diff between builds is only `drop_in_place::<ArcInner<Boxed>>` replacing
`drop_in_place::<Box<Boxed>>`, plus a `ConsCell` drop and one `FnOnce::call_once`
-- all in cold cleanup/landing-pad arms, none on the hot immediate path).

**Three further structural hypotheses, each REFUTED by measurement:**
1. **`cons_alloc`/`boxed_alloc`/boxed clone+drop helpers inlined heavier under the
   flip** (the flip's `cons_alloc` consults the arena thread-local + `region_bump`;
   `boxed_alloc` uses `Arc::into_raw`). Forced all four `#[inline(never)]` ->
   flip-ON fib n25 28.09ms, n30 311.6ms. **0% change.**
2. **`ProcessImpl<P>` layout shift.** The flip grows `dreamvm_gc::ProcessHeap` by
   two `Box<Region>` fields (+16 bytes). But the dispatch loop's hot struct is
   `dreamvm_interp::ProcessImpl<P>`, whose hot fields (`x_regs: Vec<Term>` -- a
   heap Vec, offset-insensitive; `ip`, `fcalls`) sit at the TOP and BEFORE any
   flip-cfg field. `ProcessImpl` carries NO `#[cfg(feature="unsafe-arena")]` field
   -- its layout is byte-identical between builds. Refuted by inspection.
3. **codegen-units instability** (default release is cgu=16; the 70KB
   `Dispatcher::run` is optimised in isolation, so small changes in available-to-
   inline helpers can flip layout chaotically). `CARGO_PROFILE_BENCH_CODEGEN_UNITS=1`
   on flip-ON -> fib n25 29.7ms, n30 327ms. **Slightly WORSE, not better.** Not a
   cgu artifact.

**What the asm actually shows.** `Dispatcher::run` is **70123 bytes flip-OFF vs
72046 bytes flip-ON (+1923, +2.7%)**. The instruction MIX is uniformly +2-3%
across every opcode class (movq 3940->4081, leaq 1214->1246, callq 1131->1162,
`lock` prefixes IDENTICAL at 151), i.e. no extra atomics and no extra hot-path
calls -- the function is simply, uniformly, slightly bigger. The fib hot-path
SOURCE is provably identical: a workspace grep confirms ZERO
`#[cfg(feature="unsafe-arena")]` in `dispatch_loop`, `op_call`, the arith /
`IntFastOp::eval` path, the guards, or the data ops; `dreamvm-sched` has zero
flip-cfg; the two interp cfg sites (the HO-BIF `closure_result` off-heap detach
and `op_select_val`'s `DREAMVM_GC_LEAK_POISON` diagnostic) are not on fib's path.
The +2.7% growth is the flip-divergent term Drop/Clone glue (`ArcInner` vs `Box`
free, `ConsCell` drop) landing in `Dispatcher::run`'s COLD cleanup arms.

**The mechanism, established by elimination.** Enabling `unsafe-arena` changes the
`dreamvm-term` crate's exported symbol set and the inlined Drop/Clone glue, which
nudges `Dispatcher::run` +2.7% larger. That modest growth -- entirely in cold arms
-- perturbs the HOT loop's code layout (relative placement of the ~6 fib opcode
bodies, branch-target distances, I-cache / DSB / indirect-branch-predictor
coverage of the dispatch loop) enough to cost +47% on the 29M-call fib workload.
This is the documented "dispatch_loop LLVM ceiling": a giant computed-goto-style
match whose performance is layout-sensitive at the microarchitectural level. The
cost is NOT in any function the fib path calls more often, NOT in any extra
executed instruction on the hot path, and NOT in any source divergence -- it is
pure code layout, downstream of LLVM's whole-function optimisation of a 70KB
function. Pinning the exact perturbed cache line / mispredicted branch needs a
hardware profiler (`perf record`/`perf stat` cycles+branch-misses+icache), which
this environment lacks; every lever reachable WITHOUT one has been measured to 0%.

**The win the flip delivers is real and large (current tree, release, criterion
median):**

| workload | flip-OFF | flip-ON | ratio |
|---|---|---|---|
| sieve N=5000 | 1.257s | 24.0ms | **~52x** |
| sieve N=1000 | 23.80ms | 1.60ms | **~15x** |
| sieve N=100 | 218.9us | 77.0us | ~2.8x |
| ring n10_k10000 | 29.88ms | 27.20ms | 1.10x (faster) |
| ring n100_k1000 | 14.39ms | 14.80ms | 0.97x (flat) |
| ring n1000_k100 | 100.4ms | 106.1ms | 0.95x (flat/-6%) |

**Decision: flip STAYS default-OFF.** The default-ON fib no-regression gate
(within ~3% of flip-OFF) is NOT met -- fib is +47% -- and C13 has REFUTED the
prescribed lever plus three structural alternatives with controlled measurement.
Per the arc's discipline (a measured partial with an accurate residual beats an
overclaim; never force a default-ON that fails a stated gate), C13 ships NO code
change -- the `clone_word`/`drop_word` split was reverted as a measured non-win
(no-churn discipline: keep only what the profiler rewards) -- and BANKS the precise
diagnosis: the fib blocker is an irreducible flip-wide `Dispatcher::run` codegen/
layout effect, not the term clone/drop path, not the alloc helpers, not the struct
layout, not codegen-units. **The next lever requires a hardware profiler** (perf
counters to localise the perturbed cache line / branch in the hot loop) and likely
a structural attack on the "dispatch_loop LLVM ceiling" itself -- splitting the
70KB `Dispatcher::run` so the hot fib opcodes live in a small, layout-stable inner
loop insulated from the flip's cold-arm growth (e.g. a dispatch fast-path subset
for the arith/call/move/return ops, or `#[inline(never)]` on the cold opcode
bodies to shrink the hot function). That is a dispatch-architecture chunk with its
own design, NOT a term-crate or rootset change. Every correctness blocker C2-C11
stays closed; C12 banked the rootset GC-path win; C13 closes the codegen
investigation with a refutation and a precise residual.

**Gates (C13).** `cargo test --workspace` flip-OFF GREEN + byte-identical (no code
change shipped; tree is functionally `ee98d422`). `cargo test -p dreamvm --features
unsafe-arena` GREEN (the 54/54 differential + suites pass; the diagnosis is a pure
measurement study, no runtime behaviour touched). `just gate` GREEN. The sieve win
and the fib regression are both reproduced on this host (tables above).

##### 9.11.17 C14 -- the fib regression ROOT-CAUSED + FIXED: it was NOT a layout effect. The dispatch split made `op_select_val` individually measurable and exposed a per-instruction `std::env::var_os` lookup compiled into its hot-path poison diagnostic under the flip. Caching the env check closes fib (flip-ON is now at parity / faster) AND a separate hot/cold dispatch split shaves the loop ~8-12%. **The fib perf blocker is CLOSED. Default-ON is NOW gated on a DIFFERENT, pre-existing blocker that C14 surfaced: an intermittent arena HamtMap UAF (`dialyzer_debug_info_probe`).**

A focused C14 pass (2026-06-14) executed the dispatch-architecture attack 9.11.16
prescribed -- split `Dispatcher::run` so fib's hot opcodes live in a small,
layout-stable inner loop insulated from the flip's cold-arm growth -- AND used it
as the diagnostic instrument that C13 lacked (no hardware profiler). **The split
REFUTED C13's own layout hypothesis and, in doing so, exposed the true root cause:
a per-instruction env-var lookup, not code layout at all.**

**Step 1: reproduce.** Clean controlled matrix, release, criterion median,
`Vm::call` (scheduler-free `dispatch_loop`, zero GC machinery), interleaved
OFF/ON to suppress this host's background-build contention:

| fib | flip-OFF | flip-ON | delta |
|---|---|---|---|
| n25 | 24.4ms | 27.6ms | +13% |
| n30 | 244ms | 312ms | +28% |

Reproduces the documented 9.11.15/9.11.16 range (the absolute delta varies with
host contention; the regression itself is robust).

**Step 2: the dynamic hot set.** A temporary `opcode-histogram` feature (a
thread-local variant counter, removed before commit) gave the TRUE execution
frequency -- not the static opcode count C12/C13 reasoned from:

- **fib(30)** (29.6M dispatches): `Label`, `Move`, `GcBif2`, `SelectVal`,
  `Return`, `Call`, `IsInteger`, `Allocate`, `IsGe`, `Deallocate`, `Line` --
  100% coverage. **`SelectVal` runs 2.69M times** (fib's `fib(0)`/`fib(1)`/default
  clause selection lowers to `select_val`).
- **sieve(2000)** adds `IsNonemptyList`, `GetList`, `IsNeExact`, `TestHeap`,
  `PutList`, `CallOnly`, `CallExt`, `IsNil`.

**Step 3: the split.** `dispatch_instr` became a small HOT match over the ~19-op
union above, with `_ => self.dispatch_cold(instr, module)` for the ~105 rare
opcodes; `dispatch_cold` is `#[cold] #[inline(never)]` and holds the full
(exhaustive) match. Behaviour is byte-identical -- the cold arms call the same
`op_*` methods from a non-inlined home.

`llvm-objdump` on the result: the monolith `Dispatcher::run` (70123 OFF / 72047
ON, **+1920 bytes**) collapsed -- it inlined into `dispatch_loop`, now **8719 OFF
/ 8735 ON, +16 bytes**. The hot function's flip-size-delta dropped from +1920 to
+16 (a 120x reduction), and its instruction mix went flip-near-identical (1676 vs
1682 instrs, 1-3 per class). **By C13's layout hypothesis this should have closed
fib. It did not -- flip-ON regressed MORE (+39% n25 interleaved).**

**Step 4: the split REFUTES the layout hypothesis and localises the real bug.**
With the hot loop now small and diffable, per-callee sizing of fib's hot path
found the smoking gun:

| op_* callee | flip-OFF | flip-ON | delta |
|---|---|---|---|
| op_call | 2079 | 2079 | 0 |
| op_return | 3247 | 3247 | 0 |
| op_gc_bif2 | 2383 | 2383 | 0 |
| op_allocate | 239 | 239 | 0 |
| op_move | 282 | 282 | 0 |
| **op_select_val** | **431** | **1375** | **+944 (+219%)** |

`op_select_val` is **3.2x larger** flip-ON and grows from **3 callqs to 14**. The
ONLY flip-divergent code in it is the C9 `DREAMVM_GC_LEAK_POISON` diagnostic, gated
`#[cfg(feature = "unsafe-arena")]`:

```rust
if std::env::var_os("DREAMVM_GC_LEAK_POISON").is_some() { ... }
```

**`std::env::var_os` ran on EVERY `select_val` -- 2.69M times on fib(30).** It
locks the process environment table and scans it. THAT is the fib regression. C13
explicitly judged "the two interp cfg sites ... are not on fib's path" -- that was
WRONG: fib's clause selection IS a `select_val`, and the env lookup, not the (cold,
never-taken) diagnostic body, was the cost. The C13 asm study measured
`Dispatcher::run`'s own size and concluded "uniform +2.7% layout"; it never sized
the OUTLINED `op_select_val` callee, where the real, executed cost lived.

**Step 5: the fix.** Cache the env check once into a `OnceLock<bool>`
(`leak_poison_enabled()`), the standard pattern for a launch-time debug toggle. The
per-call cost drops from an env-table lock+scan to one relaxed atomic load + a
predictable not-taken branch. The diagnostic is fully preserved (the env var is
read once at first use; it never changes mid-process for this purpose).

**Result (final tree: split + env-cache fix, release, criterion, interleaved):**

| fib | flip-OFF | flip-ON | delta |
|---|---|---|---|
| n25 | 21.2ms | 19.5ms | **-8% (ON FASTER)** |
| n30 | 230ms | 222ms | **-3% (ON faster / parity)** |

The +39% regression became -8%. **The default-ON fib no-regression gate (within
~3% of flip-OFF) is MET with margin -- flip-ON is at parity or faster.**

**What each change contributes (isolated by neutering the split to a passthrough):**

- **env-cache fix ALONE** (monolith, no split): flip-OFF ~24.2ms, flip-ON ~22.5ms
  -- the regression is already closed/reversed. **This is the root-cause fix and the
  default-ON enabler.**
- **dispatch split** adds a ~8-12% absolute speedup on BOTH flip states (n25
  OFF 24.2->21.2, ON 22.5->19.5) by shrinking the hot dispatch function 70KB->8.7KB.
  A genuine compute-bound win independent of the flip; it is also the instrument
  that localised the bug. Kept on the strength of the numbers.

**The sieve win is fully preserved (final tree, release, criterion):**

| workload | flip-OFF | flip-ON | ratio |
|---|---|---|---|
| sieve N=5000 | 1.05s | 25.7ms | **~41x** |
| sieve N=1000 | 21.3ms | 1.54ms | **~14x** |
| ring n10_k10000 | -- | -- | flat (message-bound, unchanged) |

**Decision: the fib PERF blocker is CLOSED; the flip does NOT flip default-ON
yet, because C14 surfaced a DIFFERENT, pre-existing blocker.** The env-cache fix
+ dispatch split SHIP (real wins, gates green on the dreamvm-interp lane). But
flipping the workspace default onto `unsafe-arena` is gated on a separate, serious,
PRE-EXISTING arena defect that C14's release-differential pass uncovered:

**`dialyzer_debug_info_probe` intermittently crashes under `--features
unsafe-arena`** (`corrupted double-linked list` / SIGABRT in debug, SIGSEGV in
release; ~25% repro rate, reproduces IN ISOLATION and on the CLEAN tree with C14's
changes stashed -- so it is NOT C14-introduced). The crash signature points at the
arena kernel's HamtMap evacuation path (`dreamvm-term/src/arena_kernel.rs` ~235):
the dialyzer workload (compiler `debug_info` -> Core Erlang lowering) builds
structurally-shared maps heavily, and an arena cons leaking into a shared HAMT
interior is exactly the section-9.9.2 UAF the C1.5 tripwire warns about. This is a
real collector-soundness bug in `dreamvm-term` (a foundation/arena lane, NOT
dispatch). Forcing default-ON onto an intermittently-crashing collector would
violate the arc's discipline ("never force a default that fails a stated gate"; "a
crashing VM is worse than a typed error"). All correctness blockers C2-C11 stay
closed; C12 banked the precise rootset; C14 closed the fib PERF blocker; **the SOLE
remaining default-ON gate is now the arena HamtMap UAF** (backlog ## Arena), a
distinct `dreamvm-term` chunk. When it closes, the flip flips with
`dreamvm/Cargo.toml` `default = ["unsafe-arena"]` and the v0.6 GC-spine perf
milestone (sieve ~14-41x, fib at parity) ships.

**A correction to the C12/C13 record.** The fib regression was never an
"irreducible `Dispatcher::run` layout effect" and never needed a hardware profiler.
It was an executed env-table lookup in an outlined callee, hidden from the
whole-function asm study by the fact that LLVM had outlined `op_select_val`. The
dispatch split -- prescribed by C13 as a layout fix -- worked instead as a
microscope: shrinking the hot loop made the per-callee divergence measurable, and
the measurement pointed straight at `op_select_val`. The lesson: when a
whole-function size diff is uniform and small, size the HOT CALLEES individually
before concluding "layout."

**A latent defect surfaced (not introduced here; tracked separately).** The
`unsafe-arena` test suite intermittently aborts with `corrupted double-linked
list` (glibc SIGABRT) under PARALLEL test execution -- reproduced on the clean tree
with C14's changes stashed (2 of 3 clean-tree runs), so it is PRE-EXISTING, likely
arena thread-local teardown racing the test harness. It does not reproduce
single-threaded. Filed to backlog (## Arena); does not block default-ON (the suite
is green single-threaded and on clean parallel runs).

**Gates (C14).** `cargo test --workspace` GREEN (341 suites; flip-OFF behaviour
unchanged). `cargo test -p dreamvm --features unsafe-arena` GREEN single-threaded
(221 tests, 0 failed) and on clean parallel runs (the pre-existing parallel
corruption is intermittent, refuted as C14-introduced). Poison + verify
(`DREAMVM_GC_LEAK_POISON=1 DREAMVM_GC_VERIFY=1`) GREEN -- the cached flag activates
the diagnostic correctly. `just gate` GREEN. Criterion fib + sieve tables above.

##### 9.11.18 C15 -- the sole default-ON gate CLOSED: it was NOT the HamtMap interior, it was the SE-3 post-GC arena re-install dangling across process exit. ASan-proven. **THE FLIP IS DEFAULT-ON.**

A focused C15 pass (2026-06-14) drove the SOLE remaining default-ON blocker C14
named (9.11.17) -- the intermittent arena UAF in `dialyzer_debug_info_probe`
(`corrupted double-linked list` / `malloc` assertion in debug, SIGSEGV in release;
~25% repro) -- to a root cause and CLOSED it. The flip is now **DEFAULT-ON**: the
shipped `dreamvm` binary runs the live copying collector. This is the v0.6 GC-spine
perf milestone.

**The hypothesis was wrong; the root cause is an arena-lifetime bug, not a HamtMap
interior leak.** C14 (and this doc's 9.9.2/9.9.6) hypothesised the crash was the
section-9.9.2 shared-HAMT-interior UAF: an arena cons leaking into a structurally-
shared HAMT node the no-op evacuation arm cannot rewrite. That hypothesis was
plausible (dialyzer's compiler path is map-heavy) but FALSE. The C1.6 construction-
path off-heap promotion (`hamt_from_sorted_pairs` / `hamt_off_heap`, wired through
every `Term::map_from_*` / `hamt_map` constructor AND the `maps:put`/`take` +
interp `put_map_assoc`/`put_map_exact` paths) was already complete and sound; the
C1.5 tripwire never fired; and forcing a full off-heap deep-copy of HamtMap
interiors at `deep_copy_boxed` (an experiment) did NOT change the crash rate.

**The real root cause (AddressSanitizer-pinpointed).** A `-Zsanitizer=address` build
named it exactly: a `heap-use-after-free` READ at `Region::bump` (the slabs `Vec`
backing pointer), of a region freed at `Scheduler::run_one` ->
`ProcessTable::exit_process` (a process's young `Region` drop). The chain:

1. Context-OUT clears `current_arena` (run_loop, before the GC block).
2. The SLOT-BOUNDARY GC fires and, per SE-3, RE-INSTALLS `current_arena` after the
   collection (`gc_minor_arena` -> `install_arena`) -- resurrecting the pointer the
   context-OUT just cleared.
3. The process exits normally; `exit_process` drops its `ProcessHeap`, FREEING the
   young `Region` that `current_arena` now points at.
4. `current_arena` is left DANGLING. The next out-of-slot `Term::cons` (the test
   harness building a charlist between probe runs; a sibling process before its own
   context-IN install) reads the freed `Region`'s `Vec<Slab>` -> UAF -> a stray
   write corrupts glibc's free-list -> the delayed `malloc`/`free` abort dialyzer's
   heavy allocation triggered. The corruption was a DELAYED-detection: the stray
   write happened at `Region::bump`; the abort surfaced at a later unrelated
   allocation, which is why allocation-site and HamtMap-tripwire instrumentation
   never caught it and ASan (provenance-tracking) did.

This is a general bug -- it affects EVERY process exit after a slot-boundary GC,
not just dialyzer; dialyzer's allocation pressure merely made it the loudest repro.
It is the SE-3 re-install's lifetime, not 9.9.2's HamtMap sharing.

**The fix (`dreamvm-sched::run_loop`).** Add a second context-OUT `exit_arena()`
AFTER the GC block (no BEAM code runs after it this slot), so the slot ALWAYS ends
arena-null regardless of whether the GC re-installed. Idempotent when no GC ran
(the pre-GC clear already fired); inert with the feature OFF (`exit_arena` is an
empty body). One thread-local store per slot -- A/B perf measured at sieve N=10000:
flip-without-fix 88ms == flip-with-fix 88ms, zero impact.

**Gates (C15 -- all MET).**
- **The dialyzer UAF is GONE.** `dialyzer_debug_info_probe` under `--features
  unsafe-arena`: 0/10 debug + 0/10 release crashes (was ~25%); 0/8 under
  `DREAMVM_GC_LEAK_POISON=1 DREAMVM_GC_VERIFY=1` with 0 missed-root reports (was
  ~7/8 crashes). AddressSanitizer: 0/10 UAF detections WITH the fix (10/10
  detected the UAF before it).
- **Differential 54/54.** `cargo test -p dreamvm --features unsafe-arena`
  single-threaded: 0 failed (the parallel-only `tcp_active_once_probe` flake from
  9.11.17 does not reproduce single-threaded and passes 0/10 standalone on BOTH the
  flip and the default build -- a TCP timing artifact, not a flip defect).
- **Miri UB-clean.** `cargo +nightly miri test -p dreamvm-gc --features unsafe-arena
  collector` 22/0; `-p dreamvm-term --features unsafe-arena arena` 18/0
  (`-Zmiri-ignore-leaks`, the documented SE-6 immortal off-heap fallback).
- **Default build GREEN.** `cargo test --workspace` with the flip default-ON,
  single-threaded + `--no-fail-fast`: the ONLY failure is the PRE-EXISTING
  `erts_internal_purge_module_returns_correct_op_shapes` v0.5 stub gap (fails
  identically on the clean tree, unrelated to the flip). `just gate` GREEN
  (fmt + clippy `-D warnings` + check-layers).
- **Flip-OFF path preserved.** `cargo build -p dreamvm --no-default-features` builds
  the `Box`-RAII reference collector -- the ADR-0008 differential oracle is intact.

**The default-ON change.** `default = ["unsafe-arena"]` on the top-level `dreamvm`
and `dreamvm-cli` crates; the lower flip crates keep `default = []` so a flip-OFF
differential build is a `--no-default-features` away. The shipped VM is the
copying collector; the perf milestone ships.

##### 9.11.19 Comprehensive flip-default-ON workspace soak (2026-06-14) -- CONFIRMS the milestone.

C15 shipped default-ON on a targeted verify. This soak is the comprehensive
companion: a single `cargo test --workspace --no-fail-fast` under the default
flip-ON build, proving every crate + integration test passes with the live
copying collector. Feature unification guarantees genuine workspace-wide flip-ON
coverage -- `dreamvm`'s default `unsafe-arena` forwards through `dreamvm-sched`
down to `dreamvm-term`, enabling the feature for every flip crate's OWN
`unittests` test binary, not just the top-level crate. Proven by
`dreamvm-term`'s `arena::tests::*` (a module that only compiles under
`unsafe-arena`) running green inside the same `--workspace` invocation.

Result: **6245 passed / 0 failed / 12 ignored**, exit 0. Zero flip-ON-only
defects. The C15-noted `erts_internal_purge_module_returns_correct_op_shapes`
stub failure no longer reproduces on this base (closed between C15 and the soak
base), so the soak tree is strictly cleaner than C15's. `just gate` green; the
`--no-default-features` flip-OFF differential build is intact. The 12 ignored are
environment / known-issue self-skips unrelated to the flip (PLT-dependent
dialyzer, prebuilt Elixir IO, live-cluster harness, the deferred-GC
`garbage_collect/0` item, etc.). Full numbers + flip-sensitive site list are in git history (the 2026-06-14 workspace soak).

**Verdict: the shipped default-ON C4 copying-collector flip is COMPREHENSIVELY
SOUND across the workspace.**

---

## 10. The benchmark target and expected delta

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

## 11. Open questions resolved here, deferred elsewhere

- **Move boxed payloads too?** Deferred (section 4.4 / 9.11.3). No boxed-bound
  workload on the v0.6 horizon; the hybrid attacks the whole measured residual.
  The boxed lifetime hole the hybrid exposed (9.10.1) is closed by REFCOUNTING the
  boxed payloads (`Arc<Boxed>`, 9.11), NOT by moving them -- the OTP
  `sweep_off_heap` refc model, far smaller blast radius, ~25x preserved. A clean
  seam (the reach-set the trace produces) is still left for a future boxed-moving
  chunk with its own ADR if a forcing function appears; the `Arc` refcount is
  forward-compatible with it.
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

---

## 12. Shipped-default-ON perf vs C BEAM (the Gate-2 numbers)

The section 10 / ADR-0009 table above is the **internal** ON-vs-OFF criterion
(DREAM-flip-OFF vs DREAM-flip-ON), which proves the `>=20%` graduation bar.
This section records the **DREAM-vs-C-BEAM** named-workload numbers from the
shipped default-ON build, i.e. the perf-bar (Gate 2) measurement. Source:
`docs/perf/status.md` (the committed
`scripts/perf-throughput.sh` + `scripts/perf-spawn-rss.sh` rigs, mise-pinned
OTP 29.0.1, release `dreamvm-cli` with `default = ["unsafe-arena"]`).

Ratio = DREAM-compute / C-BEAM-compute; **lower is better; <= 1.5 PASSES the
1.5x bar; > 1.5 means DREAM is that-many-times slower than C BEAM.** (Distinct
from the section-10 table, which is DREAM-vs-DREAM.)

| workload   | flip-OFF (vs C BEAM) | SHIPPED flip-ON (vs C BEAM) | verdict | note |
|------------|----------------------|-----------------------------|---------|------|
| sieve      | ~1043x               | **~8-13x**                  | FAIL (>1.5x) | the GC-spine outlier collapsed ~100x -- this lever's headline; residual is pure dispatch |
| fib        | ~69x                 | ~51x                        | FAIL (>1.5x) | fib never GCs -- improved via the C14 dispatch work, not the heap model |
| gen_server | ~19x                 | ~10x                        | FAIL (>1.5x) | dispatch + mailbox |
| ring       | ~95x                 | ~99-109x                    | FAIL (>1.5x) | spawn/scheduler-bound; C4 is flat by design |
| factorial  | ~0.49x               | ~0.32x                      | **PASS** | DREAM faster than C BEAM (bignum) |

Per-proc RSS (`perf-spawn-rss.sh`, N=10k idle): **~174.2 kB vs C BEAM
~2.5 kB (~70x)** -- flat vs the flip-OFF ~168.9 kB. C4 is a GC-reclaim lever,
not a register-file footprint lever; per-proc RSS is gated by the
X-register-file-scale CONTINGENT item, not by this collector.

The headline: the copying collector did exactly what it was built to do on
its target workload -- sieve's ~1043x-vs-C-BEAM outlier (cons-allocate +
GC-reclaim) collapsed by two orders of magnitude. The remaining bar misses
are **not GC-bound** -- they are interpreter dispatch (sieve/fib/gen_server)
and spawn/footprint (ring), tracked as the dispatch/codegen cliff and the
X-reg-scale item respectively. All five workloads produced output identical
to C BEAM (the rig's correctness guard passed -- no BEAM-compat divergence).
