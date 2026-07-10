# Term-build arena -- design + fork adjudication (task #59)

Status: Design complete. Increment 1 recommended (ship the pooling allocator +
the bounded point wins); the bump-build arena (option B) is DESIGNED HERE but
DEFERRED to a measurement-gated NORTHSTAR Term-rep program. See the companion
ADR draft `docs/decisions/00XX-term-build-arena.md` and the probe evidence
`docs/perf/runs/term-arena-probes-2026-07-11.md`.

## 0. The problem, and the one residual it attacks

DREAM allocates one heap box per boxed term node -- `Rc<Boxed>` (`boxed_alloc`,
`tagged.rs`) for every tuple, map, binary, float, bignum, ref, fun. Four
independent profiles converge on this per-node alloc as the largest structural
term-surface residual left after the cons slab pool + copying collector + the
immediate-atoms flip banked the cons axis:

- jiffy decode: `boxed_alloc` 21.6% self + ~6% `malloc`/`free`
  (`jiffy-memory-churn-2026-07-11.md`) -- the biggest cross-row lever the lane
  flagged.
- gen_server `$gen_call`: ~18.3% term clone/drop/copy
  (`genserver-machinery-2026-07-11.md` category rollup) -- the GS lane's
  honest-negative re-ranked #59 as the true gen_server lever.
- msgcopy: the boxed `Rc` alloc/free is the irreducible residual after the cons
  copy already bumps (`msgcopy-alloc-2026-07-10.md` S4).
- crypto AEAD out-copy: the outer `Rc<Boxed::Binary>` (`crypto-aead-ring`
  residual; #58b's twin).

OTP has no such per-node malloc: it builds boxed objects as flat word arrays
bump-allocated on the process heap (`HAlloc(p, need)` bumps `HEAP_TOP` by `need`
words; `erts_produce_heap` for the decode factory -- `erl_vm.h:154`,
`erl_message.h:163`). A tuple of arity N is one bump of N+1 words: a
`make_arityval(N)` header + N element words. No `malloc`, no per-node header, no
over-allocation. That is the model this task asks whether DREAM should adopt.

### The scope boundary (read before estimating)

The cons axis is DONE and out of scope here: cons cells already bump into the
per-process young `Region` (the copying collector, `c4-copying-collector.md`).
The `Region` is CONS-ONLY -- it bumps fixed 16-byte `ConsCell`s. Boxed payloads
are `Rc<Boxed>`/`Arc<Boxed>` RAII, NOT arena-resident (the GC2 lane's "Notes for
#59", `gc-micro-leads-2026-07-11.md`). So a term-build arena for BOXED nodes is a
SEPARATE allocation regime, not a routing tweak on the cons Region.

## 1. The fork, adjudicated by measurement

The task frames the fork sharply: does the arena HOLD boxes (a regime change --
GC must trace + relocate them, OTP's model) or only RECYCLE the `Rc<Boxed>`
allocations (a slab/pool, much smaller change)? I built both ceilings and
measured them (probes in the run doc). The result decomposes the residual into
two independently-attackable layers and settles the fork.

### The measured decomposition

On the isolated boxed-build cost (a jiffy-shaped 200-record tree, `instructions:u`,
deterministic to the digit):

| build path                              | vs bump floor | what it costs |
| --------------------------------------- | ------------: | ------------- |
| `Rc<Boxed>` per node, glibc (TODAY)     |     **3.11x** | malloc + free + `Rc` header + `Boxed` over-alloc + per-node free |
| `Rc<Boxed>` per node, best pool (tcmalloc) | **1.30x** | `Rc` header + `Boxed` over-alloc + per-node free |
| bump word-array (OTP `HAlloc` model)    |  1.00x floor | one bump of `arity+1` words; bulk O(1) discard |

Two layers:

1. **The malloc/free layer (~58% of the glibc build cost).** A pooling
   allocator -- or an equivalent hand-rolled slab pool -- removes it. This is the
   MAJORITY of the per-node cost.
2. **The `Rc`-structure layer (~9.5% of the glibc build cost).** The `Rc`
   strong/weak header, the `size_of::<Boxed>()` over-allocation (a 2-tuple allocs
   the whole enum, not `arity+1` words), the per-node free vs one bulk clear.
   ONLY the bump arena removes this.

**A pooling allocator captures ~86% of the total removable build cost; the bump
arena's marginal over the best pool is ~14%** (`(3.11-1.30)/(3.11-1.00)` = 86%).

### The real-row validation

The isolated-build number is a micro; the fork must hold on a real row. The jiffy
200-record encode+decode churn under a preloaded pooling allocator, zero code
change: **-16.7% (jemalloc) / -17.0% (tcmalloc) instructions.** That is the
`boxed_alloc` + `malloc`/`free` residual (~27% of the decode loop) captured at the
~58% pool rate. It would move jiffy from 2.09x toward ~1.7x. The arena's marginal
over this on the jiffy row is the ~9.5%-of-build structure layer x the build
fraction ~= low single digits.

### Fork verdict

**The pooling allocator (option A, already built -- task #27/#42) is the
boxed-build residual's real answer: large (~17% on jiffy, ~3% on gen_server),
safe, one feature flag, no term-model risk. The bump-build arena (option B)
buys a ~0.5-2.7% MARGINAL over it on real rows at the cost of a Term-rep
flag-day. Increment 1 ships the allocator; option B is deferred and gated.**

The one axis where option B beats option A: **RSS.** The pooling allocator trades
+5-12% RSS for speed (mimalloc) -- the exact reason #42 declined the default flip.
Bump + bulk-discard is LEANER than per-thread allocator arenas holding pages, so
the arena is the RSS-conservative way to capture the same win. That -- plus
allocator-independence -- is option B's genuine long-term justification, not the
speed marginal. It is why option B is designed here (section 4) and kept ready,
not killed.

## 2. Increment 1 (recommended, SHIP-NOW): the allocator + the point wins

Not a new arena. Three independent, safe, measured actions:

1. **Land the pooling allocator default (drive task #42).** The feature is wired
   (`alloc-jemalloc` / `alloc-mimalloc`, `dreamvm-cli`). Recommend **jemalloc**:
   the #27 experiment measured it at at-or-below-baseline RSS on the big heap
   (-0.8% mix-compile) and +2-5% on small heaps, vs mimalloc's +5-12% -- and RSS
   is the objection that blocked the flip. Gate: the full acceptance battery on
   the jemalloc binary (a behaviour-affecting default change, ADR 0009's
   acceptance discipline -- the >=20% unsafe criterion does NOT apply, it is a
   safe dependency swap) + the ADR 0021 necessary-FFI adjudication (a pooling
   allocator is the canonical "necessary" native dep; that is the steward's call,
   scoped in #42). **First, cheap, measurable step: run jiffy/ETF decode under the
   flag and bank the ~17% before any further term-model work.** This is the single
   highest-ROI action on the whole #59 residual.

2. **#58b -- adopt-not-copy `Term::binary` (INDEPENDENT, see section 3).** Removes
   the inner `Arc<[u8]>` byte re-copy on BIF outputs (crypto, compression, ETF).
   Different allocation from the boxed node; composes with (1).

3. **#66 -- socket single-build (INDEPENDENT, see section 3).** Elides a
   redundant SECOND charlist build at trap resume. A duplicate-work elision, not
   an allocation-model change.

Projected increment-1 wins (from the measured evidence, honest error bars):

| row              | allocator (measured/projected) | + #58b / #66 | note |
| ---------------- | ------------------------------ | ------------ | ---- |
| jiffy enc+dec    | **-17%** (measured, probe 3)   | --           | 2.09x -> ~1.7x, no term-model risk |
| gen_server       | **-3.2%** (measured, #27)      | --           | boxed envelope churn |
| binary_parse     | **-2.1%** (measured, #27)      | --           | match-context churn |
| crypto AEAD out  | --                             | #58b: the outer/inner binary copies | 2.10x residual is copy glue |
| socket list mode | --                             | #66: one build not two | trap-resume dup |
| sieve / fib      | neutral (controls)             | --           | cons-bound / immediate; no boxed build |

Error bars: the allocator numbers are `instructions:u` and deterministic; the
allocator also wins on cycles/cache (understated by ins). The jiffy -17% is
measured on the churn harness (encode+decode); decode-only would be higher.

## 3. #66 and #58b: INDEPENDENT point wins, not arena increments

The task asks whether #66 and #58b sequence INTO this program. They do not --
both are single-copy/single-build elisions orthogonal to how a boxed node is
allocated:

- **#58b (adopt-not-copy `Term::binary`)** attacks the INNER `Arc<[u8]>` byte
  copy. `Term::binary(Vec<u8>)` today does `Arc::<[u8]>::from(vec)`, which
  reallocates + byte-copies (an `Arc<[u8]>`'s refcount header must be contiguous
  with the slice, so a `Vec`'s allocation cannot be reused). Zero-copy adoption is
  a payload-representation choice (`Boxed::Binary(Vec<u8>)` or an `Arc<Vec<u8>>`
  indirection), decided on the BYTES -- independent of the OUTER `Rc<Boxed>` node
  the arena addresses. The two compose (arena bumps the node; #58b avoids the byte
  copy) but neither depends on the other. Ship #58b on its own track.

- **#66 (socket single-build)** elides building the same charlist twice at trap
  resume -- a call-flow deduplication, invariant to the per-node allocation
  strategy. Ship on its own track.

Neither belongs in an arena ADR. Recording this so a future integrator does not
bundle them and stall all three on the arena's flag-day gate.

## 4. Option B FULLY DESIGNED (the deferred bump-build arena)

Designed here so it is ready when its trigger fires (section 6). This is the
regime change: boxed payloads become flat word arrays on a per-process
variable-size bump heap, traced + relocated by the copying collector -- OTP's
model, one variant wider than today's cons-only arena.

### 4.1 Ownership model -- the fork's option B

Today `Boxed` is a Rust enum behind `Rc`/`Arc` (RAII, non-moving; the collector
treats boxed as off-heap roots via `visit_boxed_interior_slots`,
`c4-copying-collector.md` 4.4). Option B changes the REPRESENTATION of the
fixed-size, all-`Term`-interior variants to a header word + inline element words
in the young `Region` (widened from cons-only to a variable-size bump heap):

- **Tuple** -> `[HDR_TUPLE|arity, elem0, .., elem{n-1}]`. The prime target (the
  gen_server envelope, jiffy object/array, every BIF `{ok,V}`).
- **Flat Map (`SortedMap`, <=32)** -> `[HDR_MAP|size, k0,v0, ..]` (sorted).
- **Float / small Bignum** -> `[HDR_FLOAT, f64_bits]` / `[HDR_BIG|sign|n, d0..]`.

These STAY refcounted-off-heap (a header word pointing off-heap, OTP's ProcBin
model -- unchanged from today):

- **Binary (`Arc<[u8]>`), BitBinary, Resource** -- process-independent, atomically
  refcounted, shared cross-process by an `Arc` bump (arc B). Bumping their bytes
  into a moving heap is wrong (they outlive any one process's GC). A boxed header
  word in the arena points at the off-heap `Arc`; the arena traces the header,
  never the bytes. This is exactly today's off-heap discipline.
- **HAMT Map (`imbl::HashMap`), Fun, MagicRef, NativeRecord, Ref, Pid, Port** --
  variable/large/identity payloads that do not fit a flat word array cheaply.
  Keep them `Rc<Boxed>` off-heap (a boxed header pointing at the `Rc`). The arena
  holds the pointer word, not the payload. (This is the same call
  `c4-copying-collector.md` 9.9 already made for the HamtMap interior: always
  off-heap `Box`-RAII.)

So option B is NOT "arena holds every box". It is: the flat, all-`Term`-interior,
fixed-shape variants (tuple, flat map, float, small bignum) become arena-resident
word arrays; everything with an off-heap or variable interior stays refcounted,
referenced by an arena header word. This bounds the blast radius to the variants
that (a) are the hot build targets and (b) fit a bump heap.

### 4.2 GC integration -- how arena-built boxes die

The copying collector already owns the young cons Region and relocates cons cells
(Cheney scan, `TAG_MOVED` forwarding). Option B extends the SAME machinery to the
arena-resident boxed variants:

- **Reclaimed like cons (region bulk-discard).** An arena boxed word dies exactly
  when unreachable at GC; live ones are Cheney-copied to to-space (header +
  element words moved together; the arity/size in the header gives the copy
  length -- OTP's `MOVE_BOXED`). Dead ones are bulk-discarded with the from-space
  region. No per-node free, no refcount on these variants intra-process.
- **The `saw_boxed` signal generalizes.** The reclaim path already tracks whether
  a region touched any refcounted boxed head (`reclaim_dead` boxed-skip,
  `gc-micro-leads`); an arena that holds boxed word-arrays needs the scan to walk
  their interior element slots (the `visit_boxed_interior_slots` walk, today for
  off-heap boxes, becomes the in-arena header walk). The forwarding-pointer
  discipline is `tagged.rs`'s exactly: never bit-copy a tagged word across a
  relocation; synthesize the to-space word from the moved header's exposed
  provenance.
- **The off-heap variants stay refcount-reclaimed** (binary/resource/HAMT/fun):
  their `Rc`/`Arc` drops when the last arena header word referencing them dies --
  the collector decrements at reclaim, exactly the current
  `visit_boxed_interior_slots` -> last-reference hook contract (`hook.rs`, SE-12).

This is a HYBRID, like today: arena-moving for the flat variants, refcount for
the off-heap ones. The collector's correctness model (reachability trace) is
unchanged in kind, wider in reach.

### 4.3 The allocation seam

Identical to the cons Region seam (`c4-copying-collector.md` 5): `Term::tuple`
etc. bump the running process's young arena via the `current_arena` thread-local
the scheduler installs at context-IN. No constructor signature changes. The
out-of-slot fallback (loader literals, BIF setup, tests -- no arena installed) is
the heap-independent `Rc<Boxed>` form, exactly as cons falls back to `Box`-RAII
(SE-6); a literal tuple is GC-independent + immortal, OTP's separate literal area.

### 4.4 Cross-process + off-heap rules (arc-A, by construction)

The arc-A UAF class (process-independent state must be detached + atomic) holds
by construction:

- An arena-resident tuple is process-local and NON-shared (it lives in one
  process's young heap, `!Sync`). A cross-process send DEEP-COPIES it
  (`deep_copy_word` bumps a fresh word-array into the receiver's arena -- OTP's
  `copy_struct`), never aliases. This is STRICTLY simpler than today: no `Rc`
  header to atomically bump, no arc-A atomic-flag dispatch on tuples -- the copy
  is a word-array `memcpy`-shaped bump.
- The off-heap interiors it references (binary `Arc<[u8]>`, resource) are already
  atomic + detached (arc B); the send shares them by an `Arc` bump, as today.
- ETS / persistent_term / process-dictionary destinations detach to the
  off-heap `Rc<Boxed>` form (they outlive the process arena) -- the same
  `OffHeapScope` path that exists today, now the "not arena-resident" path for
  boxed too.

### 4.5 Failure / exception safety

A decode that throws mid-build must not leak or double-free. The arena makes this
STRICTLY safer than the `Rc<Boxed>` path:

- **Arena-resident partial builds cost nothing to abandon.** A half-built tuple
  tree in the young arena is just bump cursor advance; on a decode exception the
  process either GCs (dead partial roots are unreachable -> bulk-discarded) or, for
  a transient BIF scratch build, the arena's `HRelease`-style cursor rewind
  (OTP's `erts_factory_undo`) reclaims the whole partial build in O(1). No
  per-node `Rc` to unwind, no drop-glue to run on a partially-initialized node.
- **The off-heap interiors** (binary Arc) are refcounted, so an abandoned partial
  build's Arcs drop normally when the partial roots die -- no special path.

Contrast today: a decode that allocs N `Rc<Boxed>` then throws relies on Rust
RAII to drop each -- correct, but every node pays alloc+free even on the error
path. The arena pays neither.

### 4.6 Increments of option B (if triggered)

Sequenced smallest-blast-radius first, each ADR-0008-oracle-gated (byte-identical
result terms / ordering / equality / hash / ETF), mirroring N0->N3:

- **B0 (SAFE prep).** A `HeapFactory`-style bump API on the young `Region`
  (widen it from fixed 16-byte cons to variable word-arrays), validated in
  isolation with boxed still `Rc`. No representation flip yet. Oracle: green by
  construction.
- **B1 -- tuples arena-resident (UNSAFE, the flag-day slice).** Tuple becomes a
  `[HDR_TUPLE|arity, elems..]` word-array in the arena; the collector traces +
  relocates it; `deep_copy_word` bumps a fresh array on send. The single biggest
  share (envelopes, jiffy objects, `{ok,V}`). This is the C4-scale flip for one
  variant -- it pulls in the boxed-tracing machinery, so it is increment 1 of the
  program, not a standalone win. Oracle: the full ADR-0008 differential pass.
- **B2 -- flat map + float + small bignum arena-resident.** The remaining
  flat, all-`Term`/scalar-interior variants, on B1's proven machinery.
- **B3 -- the decode factory.** Route jiffy / ETF / `binary_to_term` through an
  `erts_produce_heap`-style pre-reserving factory over the arena (bulk-reserve,
  bump, `trim_and_close`) -- the decode-transient case where bulk-discard is a
  pure win.

### 4.7 What it costs

- **Reader complexity.** A second in-memory encoding of the foundation type's
  boxed payloads (word-array vs Rust enum), threaded through the collector. The
  projection model (`ReprView`) contains the blast radius to `term.rs` /
  `tagged.rs` / `dreamvm-gc` -- consumers still match `ReprView::Tuple(&[Term])` --
  but the KERNEL grows a variable-size arena trace.
- **Unsafe surface (ADR 0009).** Lands behind `unsafe-arena` (already the boxed
  gate). New unsafe: the variable-size region bump, the boxed word-array relocate,
  the header-length-driven interior walk. Miri + ASan matrix, as the cons
  collector required. The >=20% ADR-0009 criterion: B1 must clear it on a
  build-dense row (jiffy/gen_server) MEASURED AFTER the allocator has banked its
  86% -- i.e. B1 must clear >=20% on the RESIDUAL, which the probe says is the
  ~14% structure layer x build fraction. **This is the sharp risk: after the
  allocator, option B may NOT clear the ADR-0009 20% bar on any row, which is
  itself the evidence to NOT build it.**
- **Flag-day risk.** A Term-rep change. Per ADR 0013 / the narrow-term playbook,
  Term-rep programs SERIALIZE -- B1 needs a Term-rep exclusion window (no other
  `term.rs`/`tagged.rs`-touching lane in flight), like the C4 flip and the
  immediate-atoms flip. The immediate-atoms precedent is the cautionary datum: a
  SMALLER term-rep change landed net-MIXED (~1% rows, some regressions from a 6th
  tag's diffuse codegen tax). A boxed-representation flip is larger in both prize
  and risk.

## 5. Why not the hand-rolled slab pool (S4b)?

The msgcopy lane (S4) named a hand-rolled pooled-refcount slab for `Rc<Boxed>` as
"the process-row win". The probe kills it: a pooling GLOBAL ALLOCATOR captures the
same ~86% (it IS a thread-local free-list over the same fixed blocks) with ZERO
term-layer risk, while S4b carries the multi-day arc-A cross-thread-reclaim UAF
knife-edge (std `Rc` can't use a custom allocator on stable; S4b means replacing
`Rc`/`Arc` for boxed with a hand-rolled pooled refcount). S4b is strictly
dominated: same win as the allocator, more risk; less win than the arena, similar
risk. Do NOT build S4b. (The #27 allocator experiment reached the same verdict for
the process rows; the probe generalizes it with the isolated-build decomposition.)

## 6. The trigger to revisit option B

Option B is DEFERRED, not killed. Revisit when ANY holds:

1. The pooling allocator is shipped AND a re-profile of jiffy/ETF/gen_server shows
   the residual `Rc`-structure layer still clears the ADR-0009 20% bar on a real
   row (the probe predicts it will not, but a build-denser real workload might).
2. The pooling allocator is PERMANENTLY declined on RSS grounds (the #42
   objection) -- then option B becomes the ONLY RSS-conservative path to the
   boxed-build win, and its ROI flips to attractive (it is leaner than the
   allocator, not just faster).
3. A boxed-build-BOUND workload appears whose build fraction is high enough that
   the ~14% structure marginal is a >=20% row win (none on the v0.7 horizon; the
   densest measured is jiffy decode).

Absent a trigger, the boxed-build residual is owned by increment 1 (the
allocator), and option B is a NORTHSTAR Term-rep item in the backlog with this
design attached.

## 7. Open questions for the steward

1. **Allocator default flip (owns the residual).** Ship jemalloc as default (the
   RSS-conservative pick) after the acceptance battery + ADR 0021? This is the
   real #59 deliverable and it is a #42 decision. #59's evidence: it captures ~17%
   on jiffy, and no term-model program beats it by more than low single digits.
2. **Is option B ever worth a Term-rep flag-day for a ~14% structure marginal?**
   The design says no absent trigger 2 or 3. Confirm the deferral, or name a
   build-dense workload that changes the math.
3. **RSS posture.** If a long-running node's RSS is the binding constraint,
   option B (lean, allocator-independent) may be preferable to shipping a pooling
   allocator despite the flag-day. That is a stewardship weighting of RSS vs
   engineering risk, not a lane call.

## v0.8 interop reservation (2026-07-11, post-adjudication addendum)

The v0.8 Rust<->BEAM interop adds a boundary term-ownership consumer
this design's evidence base did not include: terms crossing OUT of
the VM to external Rust (`OwnedTerm` via the OffHeapTerm copy
discipline, owned typed decodes where zero-copy borrows are
unavailable by construction, per-call eval replies). Two standing
constraints on this design's future: (1) if option B (the bump
arena) ever triggers, its ownership model must treat
DETACHED-AND-SEND terms that outlive any slot as first-class -- not
an afterthought bolted onto a slot-scoped heap (timer-armed terms
already have this need; the interop makes it load-bearing); (2) the
B2/B3 conversion regression benches should carry the OWNED-decode
shape alongside the borrow shape, since the interop's hot path is
the owned one.
