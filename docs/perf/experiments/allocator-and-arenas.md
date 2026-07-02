# Allocator and arenas

## Triage note (2026-07-02 pull)

Pulled 2026-07-02 from `origin/zeek/perf-ideas` (reviewed -- full record:
`docs/perf/runs/zeek-triage-2026-07-02.md`). SCOPE NOTE: only the
global-allocator A/B sub-idea is pulled (feature-gated mimalloc/jemalloc,
safe default stays glibc). The arena sub-ideas below duplicate shipped arc-A
work and the tracked boxed-payload-arena bullet in `investigate-later.md` --
do not re-scope them from here. Treat the allocator swap as a half-day
experiment against the named per-term-malloc residual: attribute with `perf`
(works in-sandbox now) so allocator CPU visibly drops at the targeted sites,
not just wall clock. A null result is itself evidence that the boxed-payload
arena is the only real closer.

## Status

Research candidate. This collects allocation-policy experiments that sit between
today's safe `Box`/`Arc` term ownership and the existing unsafe arena feature.

## Current shape

DreamVM already has important allocation machinery:

- `Term` is a compact 64-bit value.
- Cons cells have a slab-style pool, including a thread-local fast path and a
  cross-thread registry.
- `dreamvm-term` exposes safe cons boxing and an `unsafe-arena` feature.
- Boxed tuples, maps, binaries, refs, floats, funs, match contexts, and big ints
  still go through the general boxed payload path unless a more specific
  representation applies.
- `Term::copy_into` already benchmarks many real shapes, including nested
  tuples, lists, binaries, flat maps, HAMT maps, and gen-server messages.

The current codebase does not appear to make direct use of `mimalloc`,
`jemalloc`, `bytes`, `slab`, `smallvec`, `hashbrown`, or similar crates for the
core term allocation path, although several are already present transitively.

## Candidate experiments

### Global allocator A/B

Add cargo-feature-gated builds for a proven global allocator such as `mimalloc`
or `jemalloc`, then run the existing term-copy, app-latency, spawn, and
distribution benches.

Expected upside: low to medium, but cheap to test. This may help allocation-heavy
workloads before deeper representation changes land.

Risk: low if feature-gated. Platform behavior and packaging must be explicit.

### Safe boxed payload arenas

Extend the cons-pool lesson to common boxed payloads without requiring unsafe
callers. Candidate first targets:

- small tuples
- small boxed refs and pids if they remain boxed in some paths
- match-context wrappers
- short-lived BIF temporary terms
- per-process scratch objects that never cross a message boundary

Expected upside: medium to high for record, tuple, map, and message-heavy code.

Risk: high. Lifetimes, GC interaction, and cross-process copy semantics must stay
obvious.

### Per-scheduler scratch arenas

Use resettable scratch allocation for temporary vectors and helper structures
that are known not to escape an instruction, BIF, scheduler tick, or poll cycle.
Candidate users include root-set building, packet parse scratch, BIF argument
packing, distribution event batches, and timer expiry buffers.

Expected upside: low to medium per site, broad if allocation counts confirm it.

Risk: medium. Scratch lifetimes must be narrow and auditable.

### Table-owned storage arenas

Evaluate table-owned arenas for ETS and persistent-term rows where lifetimes are
table-owned rather than process-owned. This is separate from process heap work
and may pair with single-row ETS storage.

Expected upside: medium for large tables and select-heavy workloads.

Risk: medium to high. Delete, give-away, heir, and snapshot semantics need tests.

### Exact reservation and inline storage

Use smaller safe allocation changes before inventing new memory managers:

- pre-size binary builders from opcode allocation hints
- pre-size ETF and distribution encode buffers
- use inline storage for tiny temporary vectors when profiles show allocation
- keep cold giant `Boxed` variants out of the common enum footprint

Expected upside: low to medium, with low risk.

Risk: low unless inline storage bloats hot structs.

## Fastest maintainable track

The safe track is:

- add attribution counters first
- run global allocator A/B as isolated feature builds
- reserve exactly in builders that already know sizes
- introduce narrow scratch arenas with clear non-escape rules
- keep process heap and boxed payload arena experiments behind cargo features

## Fastest-period track

The fastest absolute path may require gated unsafe or nightly features:

- custom bump allocation for process-local boxed payloads
- nightly allocator API experiments for table-owned storage
- raw tagged-pointer helpers inside the unsafe arena path
- platform-specific allocator and huge-page tuning for benchmark builds

These can be maintainable if the public default remains safe and each feature
has a stable fallback.

## Attribution plan

Bench in layers:

- `term_copy` allocation counts before allocator A/B
- tuple and record allocation microbench before boxed payload arenas
- app-latency and gen-server state loops for real tuple/map churn
- ETS insert, delete, select, and owner-exit workloads before table arenas
- distribution and socket benches before encode-buffer or receive-buffer arenas

Success criteria:

- allocation count or allocator CPU clearly drops at the targeted site
- safe builds remain the reference implementation
- unsafe and nightly tracks are isolated enough to bisect and disable

## Notes

This is related to [[experiments/boxed-term-ownership]] and
[[experiments/dependency-backed-microstructure]], but it deserves a separate
note because allocator policy can be tested without committing to a final term
ownership model.
