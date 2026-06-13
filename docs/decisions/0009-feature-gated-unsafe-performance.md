# 0009: Feature-gated unsafe performance paths

Status: Accepted
Date: 2026-05-26

## Context

DREAM defaults to `#![forbid(unsafe_code)]` per ADR 0001's layered-
architecture posture and the stewardship simplicity discipline.
This is the right default: safe Rust catches an enormous class of
bugs at compile time, and pre-1.0 DREAM is not constrained by
microbenchmark deadlines that would justify unsafe shortcuts.

But some hot paths have a genuine safety / performance trade-off
that a single implementation can't span. The first concrete example
is `dreamvm-gc` (A6 of v0.2): the safe implementation uses
`Vec<Term>` for the young and old generations and performs liveness
via `Term::eq` against roots. A BEAM-faithful copying GC at scale
would benefit from a raw-pointer arena that lays terms out
contiguously and bumps an integer to allocate; the copy phase would
be cache-friendly and avoid `Vec::drain` overhead. That arena cannot
be expressed in safe Rust without significant API contortions, and
the safe path's runtime cost is unmeasured at A6 -- C4 benchmarks
land later and may or may not show that the arena is needed.

Other v0.2-v0.5 hot paths sit in the same shape:

- `dreamvm-interp` dispatch loop: threaded dispatch (`*mut Instr`
  walking) is faster than the safe match-on-slice approach used at
  v0.1, but the safe approach is correct and not yet proven slow.
- `dreamvm-term` equality / hashing: the safe `match` against
  `Repr` variants is fine; SIMD-accelerated bulk-equality for
  binaries would need `unsafe` blocks.
- `dreamvm-mailbox` selective receive: the v0.2 safe path uses
  `VecDeque::remove(i)` (O(n) shift); a linked-list mailbox with
  raw-pointer cursors would be O(1) at the cost of `unsafe`.

Forcing every consumer to take the unsafe path is wrong (safety-
conscious deployments lose the type system's guarantees); forcing
every consumer to take the safe path is wrong (perf-conscious
deployments lose the ceiling). A compile-time choice is the
ecosystem-standard answer: `hashbrown` exposes `nightly` for
SIMD-accelerated probes; `bytes` keeps unsafe pointer arithmetic
behind a stable API; `rayon` gates `unstable` features.

## Decision

DREAM allows per-crate Cargo features that opt into an unsafe
implementation of a specific hot path. The discipline:

### 1. Safe is the default

`cargo build` (no features) produces a binary with `#![forbid(
unsafe_code)]` everywhere it applies. A user must explicitly opt
in to any unsafe path by enabling the relevant feature. Workspace
default-features must not enable any unsafe path.

### 2. Per-crate opt-in, not workspace-wide

Each crate that ships a feature-gated unsafe path names it locally
and specifically:

- `dreamvm-gc/unsafe-arena` (not `dreamvm/unsafe`).
- `dreamvm-interp/unsafe-threaded-dispatch`.
- `dreamvm-term/unsafe-simd-eq`.

Feature names signal what the unsafe enables. There is no
workspace-wide `unsafe-perf` umbrella; turning unsafe on or off is
a per-subsystem decision the operator makes consciously.

### 3. Identical public API on both paths

Enabling the feature must not change any type signature, trait
implementation, or observable behaviour beyond performance.
Downstream code (other DREAM crates, user code) must build
unchanged regardless of which path is selected. The unsafe path is
an *implementation* swap, not an *interface* swap.

If the proposed unsafe path requires a different public shape, it
is not a candidate for feature-gating -- it is a separate crate or
a deferred design decision.

### 4. `#![forbid(unsafe_code)]` stays in non-feature code

The unsafe implementation lives in a `#[cfg(feature = "unsafe-...")]`
module that has its own attribute relaxation:

```rust
// crate root
#![cfg_attr(not(feature = "unsafe-arena"), forbid(unsafe_code))]

#[cfg(feature = "unsafe-arena")]
mod arena_unsafe;

#[cfg(not(feature = "unsafe-arena"))]
mod heap_safe;
```

The unsafe module is the smallest possible kernel: ideally a single
`unsafe fn` with documented preconditions, surrounded by safe
wrappers. The blast radius of any soundness bug is bounded by that
module's surface.

### 5. Measurement gate

A feature-gated unsafe path lands only after C-tier (criterion)
benchmarks demonstrate a meaningful win on a real workload:

- **Threshold**: >=20% improvement on a representative benchmark
  that maps to a named v0.6 production workload (Phoenix LiveView,
  process churn, distribution round-trips, etc.).
- **Workload realism**: the benchmark must reflect what consumers
  actually do, not a synthetic microbenchmark that exercises the
  fast path exclusively.
- **Evidence in the ADR or scope-doc Open-questions section**:
  the benchmark output is committed; the perf claim is reproducible.

"Could be faster" is not enough. The discipline echoes
`docs/stewardship/performance-bar.md` and the v0.1 pattern of
deferring concrete cost models until a second consumer creates the
forcing function.

### 6. Differential property tests across both paths

Where possible, the safe and unsafe paths share a property-test
suite that exercises both implementations on identical inputs and
asserts byte-equal results. This is the soundness check that the
type system cannot provide for the unsafe path. UB that produces
different observable behaviour will be caught; UB that produces
"happens to work" results will not, which is why the unsafe code
must also be reviewed against established patterns (Miri runs,
`cargo +nightly miri test` in CI for the feature configuration).

### 7. CI tests both configurations

GitHub Actions runs `just preflight` in two matrix entries per crate
that ships an unsafe feature:

- `--no-default-features` (or `--features ""`): safe path.
- `--features unsafe-arena` (or whichever feature): unsafe path.

Both must pass. Adding a feature without the matrix entry is a
ADR-violation that the reviewer catches.

### 8. BEAM compatibility unchanged

Both paths produce identical observable behaviour. Per
`docs/stewardship/beam-compatibility.md`, semantics are non-
negotiable; performance differs, semantics do not. The differential
oracle (ADR 0008) runs against both configurations; both must
match C BEAM.

## Consequences

- The safe-by-default posture is preserved. Naive `cargo build`
  produces a fully safe binary; users who want the performance
  ceiling opt in explicitly.
- Maintenance cost doubles for the affected hot paths: every
  algorithmic change has to land in both implementations.
  Mitigated by (a) keeping the unsafe kernel small, (b) sharing
  the high-level structure between the two paths, (c) the shared
  property-test suite that surfaces drift.
- CI cost grows: matrix entries per unsafe feature. Acceptable;
  the cost is in seconds-per-PR, not engineer-hours.
- A natural place for the differential-oracle discipline to apply
  *within* DREAM: safe-vs-unsafe equivalence is checked the same
  way DREAM-vs-BEAM equivalence is.
- The ADR is the gatekeeper. New unsafe paths land via a per-crate
  ADR amendment (or a brief scope-doc note that cites this ADR
  and the measurement evidence). Drive-by `unsafe` blocks outside
  the feature-gated module are not allowed.

## What this does not say

- This is not permission to add `unsafe` opportunistically. The
  measurement gate (item 5) is load-bearing: without benchmark
  evidence, the safe path stays.
- This is not a workspace-wide feature. There is no
  `dreamvm/unsafe-perf` umbrella that enables every crate's
  unsafe path. The operator's choice is per-subsystem.
- This does not lift `#![forbid(unsafe_code)]` from the
  foundation crates (`dreamvm-term`, `dreamvm-error`,
  `dreamvm-atom-table`) absent a specific feature gate; the
  default attribute remains. **Amended by ADR 0013:** the narrow
  (tagged-word) `Term` representation introduces a *canonical*
  audited `unsafe` kernel in `dreamvm-term` (`forbid` -> `deny` +
  one allow-module), governed by ADR 0013 (Miri + property-oracle +
  a measurement-gated safe stepping stone), **not** by a runtime
  feature flag. The feature-gate model in this ADR remains the rule
  for swappable-*algorithm* unsafe (the gc arena `unsafe-arena`,
  threaded dispatch, the linked-list mailbox); ADR 0013 explains why
  a foundation-type *representation* change with byte-identical
  semantics is the wrong shape for a dual-maintained feature gate.
  ADR 0013 also sanctions the same `forbid` -> `deny` + audited-
  wrapper posture for unavoidable *OS-primitive* `unsafe` in the BIF
  tier (`os:putenv`/`os:unsetenv` under edition 2024), distinct from
  this ADR's *perf* gate. **As of N3 step 4 (LANDED) this canonical
  kernel now exists:** `crates/dreamvm-term/src/tagged.rs` holds the
  tag/untag/deref/alloc/dealloc primitives (Strict/Exposed Provenance,
  no int-to-ptr casts) behind safe wrappers, `dreamvm-term/Cargo.toml`
  inlines the workspace rust lints with `unsafe_code = "deny"`, and
  `lib.rs` carries the single `#[allow(unsafe_code)] mod tagged;`. Miri
  (`cargo +nightly miri test -p dreamvm-term`) is the soundness gate;
  no other module in the crate or the workspace writes `unsafe`.
- This does not retroactively affect existing crates. v0.1
  crates ship safe; v0.2 crates ship safe; the unsafe paths
  land when (and only when) C4 benchmarks justify a specific
  feature.

## First applicants

The following were identified as v0.2-v0.4 candidates for the
feature-gated unsafe pattern. None cleared the measurement gate
through v0.5; the safe path remains canonical in each case. If
the v0.6 performance bar requires it, the criterion-evidence gate
applies to each:

1. **`dreamvm-gc/unsafe-arena`** -- raw-pointer arena copy phase.
   **Now specified** (design pending measurement). The full C4
   cons-cell copying collector -- the Cheney-scan reachability trace
   replacing `ProcessHeap`'s structural-`=:=` liveness, owning the
   per-process young cons heap, consuming the landed slab pool as its
   allocation substrate -- is designed in
   `docs/design/c4-copying-collector.md`. It lands behind this feature
   per this ADR; its measurement gate (section 5) is the sieve/ring
   delta over the slab-pool baseline, entered with the measured
   residual the design's S2 isolated-kernel benchmark produces (the
   ADR-0013-section-4 "enter the unsafe with measured evidence"
   discipline). It is *additionally* an ADR-0008 differential change
   (the GC's correctness model becomes a reachability trace), so its
   gate is the full differential pass on top of this ADR's >=20%
   criterion bar. The collector is the GC-spine perf lever the slab
   pool's malloc-elimination win could not reach.

   **S2 (the isolated Cheney kernel) LANDED behind `unsafe-arena`,
   default OFF, ISOLATED + Miri-gated, NOT wired to the live GC.** The
   feature now exists and compiles two audited `#[allow(unsafe_code)]`
   modules: `dreamvm-term::arena_kernel` (the third audited module in
   that crate -- the `ConsPtr` raw-cons primitives, the `TAG_MOVED` =
   `0b111` forwarding mark, the region-private bump `Slab`, the
   word<->`Term` boundary; `dreamvm-term/unsafe-arena`) and
   `dreamvm-gc::collector` (the first audited module in `dreamvm-gc`,
   which relaxes its inlined `[lints.rust] unsafe_code` to "deny" + the
   one allow-module under the feature -- `Region`, `evacuate`, the
   two-cursor `cheney_collect` scan, `bulk_reclaim`). `dreamvm-gc/
   unsafe-arena` enables `dreamvm-term/unsafe-arena` transitively.
   Soundness (section 6): `cargo +nightly miri test -p dreamvm-gc
   --features unsafe-arena collector` GREEN (8/8 -- copy-once forwarding
   dedup on shared/cyclic graphs, improper lists, a 50k-deep iterative
   spine with no overflow, multi-slab roll-over, dead-cells-never-
   visited; no UB/UAF/provenance violation) plus the `-p dreamvm-term
   arena_kernel` primitive tests. The kernel is NOT yet called by the
   live GC (the S3 ownership flip wires `copy_into` -> `evacuate`, cons
   `Drop` -> no-op, cons `Clone` -> word copy, `gc_minor`/`gc_major` ->
   the Cheney scan), so with the feature OFF (the default) the live VM
   is behaviour-identical and `cargo test --workspace` is unchanged. The
   ADR-0008 differential pass + the section-5 >=20% measurement gate are
   the S3 gates, not S2's -- S2's gate is Miri + the copy-once /
   forwarding property tests (the ADR-0013-section-4 "enter the unsafe
   with measured evidence" discipline produces the isolated-kernel
   benchmark before S3 ships).

   **S3 (the ownership flip) attempt 1 BLOCKED (2026-06-13); the flip was
   NOT landed -- correctness over the perf win, the collector stays gated
   default OFF.** A focused S3 pass found the design's "swap three cons
   primitives + the GC entry points" framing understated S3 by a whole
   prerequisite: the `current_arena` context-switch seam
   (`c4-copying-collector.md` section 5) was never wired into
   `dreamvm-sched` (the S1 thread-local is set only inside `copy_into`
   scopes), so the global cons-`Drop`-no-op flip would leak every
   hot-path interp cons cell (owned by no `Region`) and strand boxed-
   payload `ResourceDropHook` closes + Arc decrements (cons `Drop` is the
   only path that reaches a list's boxed heads). The flip is therefore
   NOT a two-crate `dreamvm-term`+`dreamvm-gc` commit: it needs S3a (the
   scheduler arena seam, `dreamvm-sched`+`dreamvm-gc`) first, then S3b
   (the cons flip AND the boxed-trace reclamation together -- the no-op
   `Drop` makes the boxed pass a correctness requirement, coupling
   roadmap S3+S4). Full findings + the S3a/S3b sequencing in
   `c4-copying-collector.md` section 8 ("S3 attempt 1: BLOCKED"). The
   >=20% sieve/ring criterion measurement is therefore still pending S3a;
   no perf delta was measured this pass (the flip the win depends on did
   not land).
2. **`dreamvm-interp/unsafe-threaded-dispatch`** -- raw-pointer
   instruction-pointer walking.
3. **`dreamvm-mailbox/unsafe-linked-list`** -- O(1) selective-
   receive removal via raw-pointer linked list.

Each lands as a separate chunk with its own measurement evidence
and the per-crate feature gate. Until then, the safe path is
canonical.

### Landed applicant: the cons-cell slab pool (C4, the sieve lever) -- DEFAULT ON

The first feature-gated unsafe perf path to CLEAR the measurement gate.
ADR 0013 named "C4 -- arena cons cells" as a follow-on gated by *this*
ADR. The investigation that opened C4 found that DREAM's cons cells are
RAII-owned by `Term` values (freed via `Term::Drop` ->
`tagged::cons_take`), not by `dreamvm-gc`'s `ProcessHeap` (a `Vec<Term>`
structural-liveness bookkeeping structure). So the cons-allocation lever
is a slab pool in **`dreamvm-term`**, not the `dreamvm-gc/unsafe-arena`
above (which remains a candidate for the OLD-GEN promotion copy phase, a
separate axis).

- **Feature:** `dreamvm-term/safe-cons-box` -- the OPT-OUT. The slab pool is
  now the DEFAULT cons path; enabling `safe-cons-box` reverts to the safe
  `Box` path (a `#![forbid(unsafe_code)]`-clean cons path; the `cons_pool`
  module is not compiled).
- **What it swaps:** `tagged::cons_alloc`/`cons_take`'s per-cons
  `Box::new`/`Box::from_raw` for a thread-local slab + free-list
  (`cons_pool.rs`, the second audited `#[allow(unsafe_code)]` module in
  the crate). Identical public API + RAII semantics (ADR 0009 section 3);
  the difference is allocator traffic only.
- **Measurement gate (section 5) cleared:** **54.8% faster (2.21x) on
  sieve N=2000** (release, 15 interleaved reps, the named v0.6 perf-bar
  workload C4 targets), versus the >=20% threshold. Output byte-identical
  to the `Box` path (golden-vector oracle); non-cons workloads (fib,
  factorial) do not regress.
- **Soundness (section 6):** Miri (`cargo +nightly miri test -p
  dreamvm-term cons_pool`) green on the kernel + the end-to-end `Term`
  list build/clone/drop test + the cross-thread teardown regression test;
  same default permissive-provenance posture as `tagged.rs`, no new
  provenance hazard.
- **CI matrix (section 7):** the default (pool) path is covered by
  `preflight` (incl. the full `cargo test --workspace` differential); the
  dedicated `cons-pool feature matrix` job covers the `safe-cons-box`
  opt-out (Box) path + the Miri run on the default pool kernel.
- **Default is ON** -- the audited kernel + >=20% benchmark + full-workspace
  differential + Miri are all satisfied, so per this ADR the pool ships as
  the default and `Box` is the conscious opt-out.

#### Cross-thread teardown UAF: diagnosed then RESOLVED (2026-06-13)

The first default-flip attempt BLOCKED: `cargo test --workspace` under the
pool **deterministically aborted** in `dreamvm --test dets_probe` with
`double free or corruption` / a `ptr/unique.rs` non-unwinding panic -- heap
corruption. Root cause: the first-slice slab pool tied slab `Box` storage to
THREAD lifetime, but cons cells reachable from cross-thread-owned structures (a
`ProcessTable` torn down on a different thread than the `spawn_scoped` worker
that allocated the cells) outlive the allocating thread's pool. When that
thread's `thread_local` pool dropped, the slab storage was freed out from under
still-live cells; the later cross-thread `free_cell` wrote into freed memory.
The original `-p dreamvm-term`-only Miri + CI legs never exercised the
cross-crate teardown.

The fix (now landed) makes slab storage **`Arc`-owned and live-cell-counted**:
the storage is co-held by the owning `Pool` and the process-global registry, and
freed only when the slab is fully drained AFTER its pool is gone -- so a cell
outliving its allocating thread keeps its slab alive until that cell is itself
freed. The live count is split to preserve the lock-free, atomic-free HOT PATH
(a per-cons atomic was tried and erased ~40% of the win): a plain pool-local
`usize` while the pool is alive, published once to a shared atomic at
`Pool::drop`, touched by the cold cross-thread teardown path only. The
alive/dead transition is serialized under the owner's `remote_free` mutex so the
freer and `Pool::drop` never race.

Gates the resolution cleared: `cargo test --workspace` (default = pool) green
incl. `dets_probe`; `cargo +nightly miri test -p dreamvm-term cons_pool` green
incl. the new `allocating_thread_dies_first_then_freed_elsewhere` regression
test (the teardown hazard); golden-vector oracle identical on both paths; sieve
2.21x. Full diagnosis + resolution in `docs/design/c4-cons-arena.md` section 9.

## Resolved deviations

- **`dreamvm-interp` unconditional `unsafe_code = "allow"` (closed by
  F.3).** The A4-fixup HO-BIF wiring carried an unconditional
  `unsafe_code = "allow"` in `dreamvm-interp/Cargo.toml` to permit a
  single `unsafe` deref in `ProcessImpl<P>::apply_fun`: it recovered a
  `&mut ProcessBifCtx<'_>` from a type-erased `*mut ()` carried through
  a layer-5 `BifCtx` trait. This violated item 4 of this ADR (unsafe
  must live behind a per-crate feature gate, not an unconditional
  allow) and carried no measurement evidence (item 5) because it was a
  *correctness/layering* workaround, not a perf path. F.3 removed it:
  `BifProcess` gained a `Ctx<'a>` generic associated type so layer 5
  names the layer-7 `ProcessBifCtx<'a>` directly, the `BifCtx` trait
  and raw-pointer hatch are deleted, and `dreamvm-interp` is back to
  `unsafe_code = "forbid"`. The lesson reinforced: a lifetime-carrying
  layer-7 type crossing a layer-5 trait boundary is a GAT problem, not
  an unsafe problem.
