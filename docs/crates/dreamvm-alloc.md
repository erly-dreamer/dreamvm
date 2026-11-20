# dreamvm-alloc

Layer: 4 (foundation above erly, with no internal runtime dependencies).

## Purpose

`dreamvm-alloc` counts each VM's heap allocations by memory category so that
`erlang:memory/0,1` can report real numbers. It observes allocations; it does
not own heaps, terms, processes, VM identity, or any allocated value, and it
never changes which allocator provides or frees a block.
[ADR 0052](../decisions/0052-observe-vm-allocation-origins.md) records why
DREAM measures memory this way.

## The model

- An **account** counts the live requested bytes charged to it. A
  `VmAccounting` holds one account per `AllocationCategory`: processes, atom,
  binary, code, ETS, and other.
- A **scope** is the account that new allocations on the current thread are
  charged to. `AccountingContext::enter` and `with_scope` set it and restore
  the previous scope when they end, on return or unwind. Allocations made with
  no scope are host allocations and are not counted. `with_current_category`
  switches category within the current VM's scope.
- **`Allocator`** wraps the real allocator and is installed as the process's
  global allocator. A block allocated inside a scope is charged to that
  scope's account, and its origin is found again when it is freed: by the
  chunk it sits in (jemalloc backend, scheduler threads) or by an entry in a
  slim address index (every other backend and thread). Freeing the block
  releases the charge, on whichever thread frees it and whatever scope is
  active then. A tracked block keeps its account when resized; a host
  block stays a host block even when resized inside a scope.
- **Origin slots.** Each account leases one of 4094 slots from a static
  table; slot 0 means no origin. A slot whose account dropped is retired and
  recycled once its live bytes reach zero. The scope's slot is mirrored in a
  destructor-free thread-local `Cell<u16>`, which is all the allocator reads
  on the hot path. `VmAccounting::try_new` reports `OriginsExhausted`;
  `new` falls back to an account that refuses snapshots.
- **Placement (feature `jemalloc`).** With `Allocator<tikv_jemallocator::Jemalloc>`,
  each slot owns an explicit jemalloc arena whose extent hooks round requests
  to 2 MiB chunks, record the chunk's slot in a static chunk map, and retain
  the chunk forever. `use_thread_caches` opts scheduler and bounded
  code-loading workers in: each then allocates in the slot's arena through an explicit per-slot tcache, destroyed
  at thread exit. Other threads allocate from the automatic arena and are
  tracked in the slim index; blocks of an arena freed on those threads go
  through `MALLOCX_TCACHE_NONE`.
  The live extent table copies the default purge hooks before replacing alloc
  and disabling dalloc/destroy. Retained mappings alone do not establish an
  inability to purge pages, and elapsed idle time is not a purge receipt.
  Category counters measure live requested bytes, independently of retained
  arenas and OS residency. `flush_thread_caches` returns a thread's
  cached blocks to their arenas.
- **`OriginAllocator`** handles serve allocator-aware containers. A handle
  captures the current scope's account when created and keeps it for the life
  of the buffer. Once `Allocator::observe_global` has confirmed the installed
  global allocator, new handles charge their account directly, with no index
  entry. A handle created before that point allocates through the ordinary
  global allocator for its whole life, so blocks are always freed through the
  same path that allocated them.
- **Snapshots.** `VmAccounting::snapshot` reports every category, `system`
  (atom + binary + code + ETS + other, as `erlang:memory(system)` defines it),
  and `total`. It refuses until the embedder calls
  `certify_complete_contexts` with the `GlobalObservation` from
  `observe_global`, promising that every allocating VM context enters a scope.

Counting is exact: an allocation's requested size is charged once and
released once. Clones and shared references add nothing. An account lives as
long as any block or handle charged to it, so blocks freed after their VM has
shut down still release correctly.

## Contract and invariants

- `provider.rs` is the crate's only `unsafe` code. Pointers and layouts pass
  to and from the inner allocator unchanged; no header is added and caller
  blocks are not read except to copy them during a resize.
- Addresses are index keys only. No pointer is rebuilt from a key.
- The slim index keeps a counting filter in front of its shards, so the free
  of a block that was never tracked takes no lock. A counter is nonzero while
  a tracked block hashes to it, so a collision costs a lock, never a wrong
  answer.
- Extent hooks never allocate through the global allocator and never unwind,
  refuse a non-null `new_addr`, and have no `dalloc`, so a chunk's origin never
  changes while the process runs.
- A block's index entry is removed before the block is freed, so another
  thread cannot be handed the same address while a stale entry exists. A
  duplicate key on insert aborts, because it means that rule was broken.
- The index tables allocate from `System` directly, so it never re-enters the
  observing allocator while holding a shard lock.
- Resizes stay in the backend's own `realloc`; the charge moves by the size
  difference. A tracked block is resized while its index shard is locked, so
  if it moves, its old address cannot be handed out and admitted by another
  thread before its entry moves. A refused resize changes nothing. If the
  index cannot record a moved block because the process is out of memory for
  allocator metadata, the process aborts, as an out-of-memory allocation
  would; counts are never silently left short.
- A refused allocation frees only the block it just obtained. A resize the
  backend refuses leaves the original block, its bytes, and its charge
  untouched.
- Each account has sixty-four cache-padded stripes. The first sixty-three
  threads to charge own a stripe outright and update it with a plain load and
  store, since no other thread writes it; later threads share the last stripe
  with an atomic add. A block may be released on a different stripe than it was
  charged to, so only the sum of stripes is meaningful; a snapshot that races a
  charge and its release can read a negative sum and reports it as zero.
- Counters cannot overflow: they sum the sizes of live, disjoint allocations.
- Entering a scope never allocates. Freeing never reads the thread-local
  scope, so it works during thread teardown. Entering a scope after the
  thread-local has been destroyed is treated as "no scope".
- Scope guards are dropped in reverse creation order, on their own thread,
  before the holder suspends. Debug builds panic on an out-of-order drop
  rather than silently charging an ended scope.

## Installation

The `dreamvm` CLI installs `Allocator` around its selected backend (jemalloc
by default), calls `observe_global` before creating any VM, and certifies the
VM's `VmAccounting`. An embedder that wants snapshots must install the
allocator, call `observe_global`, and certify complete contexts itself.

The current runtime does not consume these accounts yet: its scheduler and
helper threads enter no VM scope, so only boot allocations are charged and
nothing reads `snapshot`. `erlang:memory/0,1` instead answers from the
`OriginAlloc` category counters in `dreamvm-core-heap`, the process table,
and the atom table (`memory_items` in `dreamvm-core-exec`). Joining the
runtime to `VmAccounting` means entering the VM's context on every VM thread
and charging each `OriginAlloc` category to its account, the context cut ADR
0052 describes; until then the CLI's certification covers boot only.

## Out of scope

- A second heap, root, value, or process owner.
- Estimated sizes, host-wide totals, or categories OTP does not report.
- Choosing or tuning the underlying allocator.

## Testing

Tests sit beside the code and run with the observing allocator installed, as
the CLI does. They cover exact charging across layouts, zeroing and resizes,
refusal paths using a backend that can be told to refuse, cross-thread and
post-shutdown release, thread teardown, scope restoration on unwind, and
out-of-order guard drops. `tests/origin_allocator_uninstalled.rs` runs with
an ordinary global allocator and checks that handles still work and nothing
can be certified.

Run the crate's tests with and without `--features jemalloc`; the second set
adds a placement oracle (every live block of a cached thread sits in the chunk
of the origin it is charged to), recycling, tcache opt-in, destroyed-cache
frees, handle growth, chunk alignment, and a re-exec with `tcache:false`.
Run them again once with `tikv-jemalloc-sys/debug`.

CI runs strict clippy and the tests under Miri with
`-Zmiri-strict-provenance`. Miri cannot execute jemalloc or the extent-hook
ABI, so it covers the Rust side (`placement.rs`, the slim index, the account
table); the FFI boundary is covered by the oracle. Any change to `provider.rs`
must pass Miri. Feature `count-allocations` adds a per-thread allocation
counter (`thread_allocations`) for tests that bound allocations per operation.
It includes global allocation/reallocation and allocator-aware direct
allocation/resize requests. Direct zero-sized requests and deallocation do not
advance it. Installed-provider controls exercise both routes before relying on
an allocation bound.

## Performance

The observer adds work to every allocation and free in the CLI process, so
changes to the allocation path need a matched A/B measurement against the
current code (same source otherwise, same backend, pinned CPU, interleaved
runs, `instructions:u` and user CPU), using the ring workload or another
allocation-heavy one. `benches/allocation.rs` holds fixed-work alloc/free
workloads (scheduler thread, thread without caches, host, growth, eight
threads); run them under `perf stat` against a base build, interleaved.
Simple changes that cost no readability are worth
taking even when the gain is small.
