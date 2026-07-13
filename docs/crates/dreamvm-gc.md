# dreamvm-gc

Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## Purpose

`dreamvm-gc` owns DREAM's per-process heap and garbage collector. Each BEAM
process has one `ProcessHeap` with young and old generations. Collection runs
synchronously while that process owns a scheduler slot; it does not stop other
processes or other scheduler threads.

This crate also owns the collector-facing contracts around root rewriting,
resource cleanup, heap-size policy, collection statistics, and the scheduler's
current-arena seam. It is sans-I/O and has no async runtime dependency.

## Ownership boundary

A `ProcessHeap` and every term allocated in its regions belong to one process.
The scheduler may move the process between scheduler threads, but only one
thread may run or collect it at a time. Process-owned terms must not escape into
shared state or cross-thread queues as raw `Term` values. Detach them into an
`OffHeapTerm`, or copy them into the destination process, before crossing that
boundary.

This is an ownership rule, not a sandbox. The in-process heap assumes validated
bytecode and complete runtime bookkeeping. Hostile workloads require a process
or OS isolation boundary; VM-owned regions do not provide one.

## Collector configurations

The crate maintains two implementations behind the same `ProcessHeap` API.

### Snapshot collector

With `unsafe-arena` disabled, young and old generations are `Vec<Term>`
snapshots. The scheduler copies root values into the young generation. Minor
and major collection use structural `Term` equality to decide which top-level
snapshots remain live. This path uses safe Rust and remains the reference and
feature-matrix fallback.

### Arena collector

With `unsafe-arena` enabled, cons cells allocate into process-owned bump
regions and the live collector uses Cheney evacuation:

- Roots are mutable `Term` slots, not copied values.
- A minor collection evacuates reachable young cons cells into the existing
  old region and rewrites roots and interior pointers in place.
- Existing old cells remain in place but are scanned for pointers into young
  from-space.
- A major collection evacuates both generations into one fresh young region.
- Forwarding marks ensure that shared and cyclic graphs move once.
- Boxed payloads do not move. Their interior `Term` slots are traced, and dead
  boxed payloads are reclaimed after the trace.
- From-space regions are reclaimed only after every live pointer has been
  rewritten.

`dreamvm-gc` itself leaves this feature disabled by default. The `dreamvm`
facade and the `dreamvm` CLI enable it in their default feature sets. Disabling
the facade feature selects the snapshot implementation without changing the
collector API.

The audited unsafe code is limited to the arena and collector boundary. ADR
0009 defines the feature-gate and verification rules; ADR 0013 defines the
tagged-word and provenance rules that the collector relies on.

## Root contract

`Rootset<'a>` stores `&'a mut Term` slots. The arena collector must rewrite a
slot when its referent moves, so a root value copied out of its owner is not
sufficient. The lifetime keeps the process fields borrowed until the
collection finishes.

Root completeness is a safety invariant. The scheduler gathers all
heap-bearing process state at the collection point, including:

- X registers and the Y stack;
- process dictionary keys and values;
- mailbox messages;
- the caught stacktrace and active exception;
- parked higher-order BIF continuations and their scheduler mirror;
- pending process-dictionary writes and I/O option terms;
- outbound distribution terms parked across the slot boundary.

Identity-only fields such as the parent pid, group leader, and sequence trace
identity do not contain process-heap pointers and are not term roots.

The arena build currently roots the full allocated X and Y register storage at
ordinary slot-boundary collections. Earlier attempts to infer a smaller live
extent from the resume instruction omitted live values at some suspension
points. Conservative retention costs memory; an omitted live root causes a
use-after-free. Narrowing must wait for an exact, independently verified
liveness source.

The collector assumes exclusive access to the process and its roots for the
entire pass. A root slot or boxed interior omitted from the trace may retain a
pointer into reclaimed from-space. `DREAMVM_GC_VERIFY` and
`DREAMVM_GC_LEAK_POISON` provide expensive diagnostic checks for this class of
bug; they are debugging aids, not substitutes for a complete root contract.

## Collection semantics

### Minor collection

`gc_minor_roots` collects young space unless either the minor-collection
counter has reached `max_minor_gcs` or old space is already full. In those
cases it runs a major collection instead.

Surviving young data moves to old space. The young generation is reset and the
minor counter increments. Old-space capacity is fixed between full sweeps, so
repeated promotion eventually forces a major collection instead of allowing
dead promoted data to accumulate without bound.

### Major collection

`gc_major_roots` collects both generations into a fresh young generation. It
discards old space, sets `old_limit` to zero, adjusts the young limit to the
surviving live set, and resets the minor counter. This matches OTP's
post-full-sweep single-heap shape.

### Hibernate

`hibernate_roots` uses the major-collection path so dead terms still pass
through resource cleanup. It then reduces the young limit to
`max(INITIAL_HEAP_SIZE, live + 1)` and leaves old space unallocated.

The slice-taking `gc_minor`, `gc_major`, and `hibernate` methods are convenient
entry points for the snapshot model and unit tests. Runtime integration should
use the mutable-root variants so the arena collector can rewrite pointers.

## Heap sizing and collection triggers

The public size policy follows the pinned 64-bit OTP 29.0.1 reference:

- `INITIAL_HEAP_SIZE` is 233 words (`erl_vm.h::H_DEFAULT_SIZE`).
- `heap_sizes_slice()` exposes OTP's 137-entry Fibonacci-plus-growth table
  (`erl_gc.c::erts_init_gc` and `erts_next_heap_size`).
- `DEFAULT_MAX_MINOR_GCS` is `u16::MAX`
  (`erl_init.c::erts_max_gen_gcs`).
- `BIN_VH_MIN_SIZE` is 46,422 and `next_bin_vheap_size` applies OTP's floor
  and table rounding.
- A new heap has no old-generation allocation. The first tenure sizes old
  space; a full sweep discards it again.
- Full-sweep resizing grows to fit a large survivor set in one step and shrinks
  a mostly empty heap back toward the minimum.

`young_limit` is a collection threshold, not a Rust allocation capacity. The
arena scheduler installs the process's young region at context-in and clears it
with `exit_arena` at context-out. `arm_alloc_pressure_cap` and
`young_alloc_pressure` let cons allocation request an early yield when the
young threshold is crossed. The scheduler then collects at the slot boundary.
The pressure flag is inert in the snapshot build because cons allocation does
not use a process region there.

The pressure check cannot interrupt a single Rust BIF while that BIF is
building a large result. Such a call can exceed the young threshold before it
returns to the interpreter's yield check.

## Arena access

`ProcessHeap::install_arena` and `exit_arena` implement the scheduler's raw
context-in/context-out protocol. `young_region_ptr` exists for that protocol;
it must not become a general allocation API.

Bounded Rust code that must copy directly into a process heap uses:

```rust,ignore
let mut arena = unsafe { heap.young_arena() };
let copied = source.copy_into(&mut arena);
```

`young_arena` is unsafe even though its exclusive borrow is lifetime-bound.
The returned `Term` does not carry the region lifetime. The caller must put
every copied term and every copy of it into the same process's root set before
collection, or prove that none can be observed after the region is reclaimed.
Terms must not be read across collection unless the collector traced and
rewrote them.

## Resource cleanup

`ResourceDropHook` is invoked before the collector releases a dead boxed
resource term. A hook must not allocate into the heap being collected and must
not panic. Hook order is unspecified.

The runtime installs `ForceCloseResourceDropHook`. It closes a resource only
when both the outer boxed term and the inner `ResourceRef` are on their last
reference. This preserves a resource that is still held by another term copy,
another process, or a runtime resource table. Explicit close remains the right
path for scarce resources such as sockets; GC handles final cleanup.

## Statistics and accounting

`GcStats` uses 64-bit BEAM machine words for every survivor and reclaimed
counter. Snapshot collection sums each candidate's flat heap size. Arena
collection counts every cons cell as two words and counts boxed payloads reached
by its trace using their shallow BEAM footprint. Because arena boxes are
separate allocations rather than members of a generation region, their words
land in `unattributed_kept` or `unattributed_dropped` instead of receiving
invented young/old provenance. Forwarding marks preserve the exact source
generation for cons survivors during a major collection.

`GcAccounting` aggregates completed collections and `total_dropped()` for
`erlang:statistics(garbage_collection)`. `reduction_cost` applies OTP's
`gc_cost` formula to `total_kept()`, while `hibernate_reduction_cost` includes
the hibernate resize term.

The public unit now matches OTP, but the totals are not byte-for-byte OTP
measurements in every case. Arena reclamation can count a directly held box
when the collected reference releases its final outer owner. A nested box freed
only by its parent box's destructor is not visible to that pass. Large HAMT maps
also retain the lower-bound sizing documented by `Term::heap_word_size`, and
DREAM has no separate resize-copy word count for ordinary collection. These are
representation differences, not mixed counter units.

## Public surface

- `ProcessHeap`: allocation, sizing, collection, hibernate, and arena context.
- `Rootset`: construction and iteration over mutable root slots.
- `GcStats`, `gc_cost`, and `GcAccounting`: per-pass and per-VM accounting.
- `ResourceDropHook` and `ForceCloseResourceDropHook`: dead-resource cleanup.
- `INITIAL_HEAP_SIZE`, `DEFAULT_MAX_MINOR_GCS`, `BIN_VH_MIN_SIZE`,
  `heap_sizes_slice`, and `next_bin_vheap_size`: OTP-facing size policy.
- `arm_alloc_pressure_cap`, `young_alloc_pressure`, and `exit_arena`:
  scheduler context and pressure plumbing.
- With `unsafe-arena`, `Region` and collector helpers are exposed for the
  collector's diagnostics and focused tests. Application code should use the
  `dreamvm` facade instead of building against these internals.

## Dependencies and exclusions

The only runtime dependency is `dreamvm-term` at layer 4. Criterion is a
development dependency for `gc_pause`. The crate does not depend on scheduler,
process, resource, or I/O crates; higher layers supply roots, hooks, and timing.

This crate does not own:

- scheduling policy or the decision to request a collection;
- cross-process message copying or off-heap retention stores;
- atom lifetime;
- VM-level resource caps or hostile-tenant isolation;
- concurrent or incremental collection;
- JIT stack maps.

Those concerns require coordination in their owning layers. They should not be
inferred from `ProcessHeap` or added here as speculative variants.

## Verification

Run the crate in both collector configurations:

```bash
cargo test -p dreamvm-gc
cargo test -p dreamvm-gc --doc
cargo test -p dreamvm-gc --features unsafe-arena
cargo test -p dreamvm-gc --features unsafe-arena --doc
```

Run the audited arena kernel under Miri when changing pointer classification,
forwarding, rewriting, or reclamation:

```bash
cargo +nightly miri test -p dreamvm-gc --features unsafe-arena collector
```

Use the full project gates for runtime integration changes:

```bash
just gate
just preflight
```

Relevant reference material:

- `docs/decisions/0008-differential-testing.md`
- `docs/decisions/0009-feature-gated-unsafe-performance.md`
- `docs/decisions/0013-narrow-term-representation.md`
- `docs/design/c4-copying-collector.md`
- `docs/stewardship/test-discipline.md`
- OTP `erts/emulator/beam/erl_gc.c`, `erl_vm.h`, and `erl_init.c` in the
  pinned source tree
