# 0061: Commit bounded effects in place and derive allocation origin from placement

Status: Accepted in part. Counters and laws, the small stop type (with the
576-byte ratchet below), allocation-origin placement and eligible dispatcher
effects are implemented. Peer/self sends, eligible alias replies and local
monitor/demonitor have production consumers. Full single-copy delivery,
workspace reuse and the complete gen_server transaction laws remain open.
Date: 2026-10-18

Amends: ADR 0052 (the origin index and the "does not reopen ... allocator
arenas" sentence). Clarifies: ADR 0043 (owner-local arrival and
prevalidate-then-commit) and ADR 0051 (single-copy same-owner delivery under
heap-copy-only Fragment installation). Production replacement follows ADRs
0048 and 0051.

Relates to: ADR 0009 (unsafe paths), ADR 0041 (term ownership), ADR 0045
(Rust and BEAM share one process), ADR 0049 (B5), ADR 0059 (run lease
custody), ADR 0060 (slot-scoped storage), and the
[runtime operation costs](../design/runtime-operation-costs.md) boundaries (the
historical S3 design note is retired in Wave 6 and retained in Git history).

## Context (October 18 attribution)

The dispatcher commits a send inline only when the target is a pid on the
same owner and the message is built from tuples, lists and immediates. Alias
sends, self-sends, messages holding a pid or a ref, and every process BIF with
an effect (monitor and demonitor among them) stop the dispatcher with a
`Requested` or `SettlementReady` error. The scheduler settles them, rebuilds
the dispatcher iteration and re-enters. An alias send also leaves an alias
signal that the receiver converts in a separate drain slot. A gen_server call
therefore takes four slots where OTP takes two, and 41 percent of its
instruction gap runs under settlement. Messages that take the general path are
copied twice, into a Fragment and then into the receiver.

Each effect also builds its scratch: a postpublication containment with a
9,968-byte terminal cleanup owner, a graph-copy plan of seven to ten vectors,
and arrival storage. The interpreter's error type is 728 bytes because one
variant carries a whole process-BIF completion, the pending send holder is
6,784 bytes and moves through each settlement helper, and the task is 38,560
bytes and is moved before it is boxed at spawn.

Every allocation then pays the ADR 0052 origin index: a reference-count
clone, a sharded lock and a hash insert on allocation, and a lock and hash
remove on every free, tracked or not. The measured overhead is about 350
instructions per pair in isolation and 300 to 830 in the VM, against about 40
for the plain backend, and the index is the second-largest gen_server
cache-miss source.

## Decision

### Owner-local effects apply directly when the receiver is quiet

For a sender holding its `RunLease` and a receiver on the same owner, a
message, alias message, monitor or demonitor commits inside the dispatcher.
When the receiver has no pending signal, no claimed arrival, and is not in a
state that defers its mailbox (the predicate the fitting send already uses),
the effect is applied to the receiver now, by the same function the
receiver's drain would run. Otherwise it is appended to the receiver's
owner-local signal lane, as settlement does. For a self-send the predicate is
the sender's own, including no requested self-signal drain.

This clarifies ADR 0043's owner-local arrival paragraph: direct application
under this predicate is the receiver-side processing of an arrival that no
earlier arrival can precede. The per-pair law is unchanged. An effect that
misses the envelope is settled before the dispatcher resumes, so it is
applied or appended before any later inline effect from the same sender.

Alias liveness is decided where it is decided today, by the receiver-side
alias fold, now one function shared by the drain and the inline commit. Only
the alias owner changes alias state, and it cannot run during the sender's
slot.

Links, unlinks, registered-name and port targets, cross-owner targets,
seq_trace and send-trace senders, and `monitor/3` with `{tag, T}` stay on
settlement until a later decision widens them with their own evidence.

### Same-owner delivery copies once

A same-owner message is copied from the sender heap into the receiver heap by
the direct copier, with no Fragment, and placement keeps OTP's strict-fit
rule on OTP's flat size. The message purpose admits identity records; payload
families join one at a time, each with its own differential. A self-send with
an on-heap queue installs the existing word and copies nothing, as OTP does.
Messages holding a literal origin, a family not yet admitted, or a
cross-owner target keep the detached Fragment path. That path is the same
authority with a wider envelope, not a selector. This does not change ADR
0051's heap-copy-only Fragment installation or reopen Slice 5c attachment.

### Reservations are hoisted, not removed

A per-scheduler effect workspace holds the containment for one dispatcher
run, an empty terminal cleanup owner, arrival storage, message-copy scratch
and receive-trace route buffers. It is filled fallibly at slot entry. Each
effect checks the capacity it needs before its first visible mutation and
allocates nothing afterwards. This satisfies ADR 0043's rule that every
disposition prevalidates its fallible allocation before the infallible tail:
the reservation is retained by the scheduler rather than made per effect. A
refused refill makes every inline effect miss to settlement. A caught panic
after publication consumes the containment and ends the slot, as today.

### Hot-path stop and holder types are small

`InterpError` is at most 64 bytes. The process-BIF completion now lives in the
process and the stop carries a token, which took the type from 728 to 576
bytes; a `const` assertion holds that figure and ratchets down as the other
large variants (stateless BIF settlement, resident exception unwind and
materialization, map-element settlement, lexical root admission, record
puts) move their payloads into process-owned storage the same way. A completion,
pending send or settlement holder lives in storage the boxed task already
owns, and the stop carries a token. Settlement helpers take holders by
reference. The task is boxed where it is built. Mutually exclusive settlement
holders share one slot once a corpus-wide assertion proves the exclusivity.

### Allocation origin comes from placement (amends ADR 0052)

`Allocator<A>` keeps one public type and one activation contract
(`from_allocator`, `observe_global`), so every embedder that installs it keeps
exact `erlang:memory`. The origin structure is chosen by the backend type at
compile time, not by a runtime selector:

- `Allocator<Jemalloc>` (the CLI and the recommended embedding) uses
  placement-derived origin, below.
- `Allocator<A>` for any other `GlobalAlloc` (`System`, mimalloc, an
  embedder's own) keeps an exact sharded index in its slim form: one address
  hash, one shard lock, no reference-count operation. The current index is
  deleted in both cases.

For the jemalloc backend, replace "a safe sharded index keyed only by object
address" with placement-derived origin:

- Each VM origin (VM and category) owns one explicit jemalloc arena, created
  with its own extent hooks. The hooks wrap the default hooks: `alloc` rounds
  the request to a whole number of 2 MiB chunks at 2 MiB alignment and records
  each chunk's origin in a static chunk map; `dalloc` is absent, so extents
  are retained and a chunk never leaves its arena; a non-null `new_addr` is
  refused.
- Scheduler and dirty-scheduler threads pass the origin's arena and an
  explicit per-thread tcache for that origin; they opt in with
  `use_thread_caches`. Every other thread that allocates under a VM scope
  (Thread homes, Tokio workers, embedder threads) takes its blocks from the
  backend's automatic arena and records them in the slim index. Measurement
  rejected passing the origin's arena with `MALLOCX_TCACHE_NONE` there: it is
  exact but costs 5.4 times the instructions per pair of the previous index
  and 9 times at eight threads, because every block goes through the arena
  lock. A counting filter in front of the index shards makes the free of an
  untracked block a single load, so the host path stays lock-free. A block in
  an origin's arena freed on such a thread still resolves through the chunk
  map and is freed with `MALLOCX_TCACHE_NONE`. VM frees on an opted-in thread
  pass that thread's tcache for the origin, or `MALLOCX_TCACHE_NONE` after the
  thread's caches were destroyed. Host allocations and frees use the automatic
  arena and tcache. A tcache therefore holds only its own origin's blocks.
- The origin of a freed pointer is one chunk-map load; the size is the
  `Layout` that `dealloc` receives. Charges use the existing striped account,
  reached through a static origin table without a reference-count operation.
- `OriginAllocator` handles capture an origin and allocate in its arena.
- Origin arenas are recycled. When a VM's accounting drops, its tcaches are
  flushed and each origin is retired; an origin whose live bytes reach zero
  returns its arena to a free pool, and the next VM origin reuses it. Since
  `dalloc` is absent, every chunk stays in its arena, so reuse is exact once no
  block of the old origin is live. An origin that still has live blocks (a
  value leaked across threads past VM drop) stays retired.

Unchanged obligations: one exact charge of the requested layout, release on
final deallocation on any thread, during TLS teardown and after VM shutdown,
no object header, no callback that allocates or unwinds, alignment and zeroing
preserved, refusal through the fallible allocation contract, no tracking
disable, queries through the retained publication protocol, `total =
processes + system`.

New limits, stated rather than hidden:

- Explicit arenas share jemalloc's 4095-arena limit with the automatic arenas.
  Recycling bounds the number of simultaneously live VMs, not VMs created over
  the process lifetime (about 660 live VMs with retired origins on a 32-thread
  host). Exhaustion is a typed accounting error and that VM reports
  `erlang:memory` as `notsup`.
- Explicit tcaches (limit 4093) take no part in jemalloc's tcache GC; they are
  destroyed at thread exit. `flush_thread_caches` returns a thread's cached
  blocks to their arenas; the scheduler park hook that calls it is not wired. Exhaustion
  falls back to `MALLOCX_TCACHE_NONE`, which stays exact.
- Non-jemalloc backends, and runtime threads that did not opt in to caches,
  observe through the slim index: exact, with a shard lock per tracked
  allocation pair and none for an untracked free. An embedder that installs no `Allocator`
  reports `erlang:memory` as `notsup`, as today.
- Miri cannot execute jemalloc or the extent-hook ABI. Strict-provenance Miri
  covers the Rust side of the provider over a `cfg(miri)` chunk source; the
  FFI boundary is covered by an in-crate placement oracle (every live block's
  chunk origin equals its charged origin), conservation, cross-thread,
  teardown, exhaustion and fault tests, also run against jemalloc's debug
  build.

This replaces ADR 0052's sentence "This does not reopen object headers,
allocator arenas or a second backend" with: "This does not reopen object
headers; allocator arenas are selected by ADR 0061 as the origin structure of
the jemalloc provider, and a slim index remains the origin structure for other
backends." The provider module remains the
one audited allocation-forwarding exception of ADR 0052. Its unsafe surface
grows by the jemalloc FFI calls and the extent-hook callbacks, and grants
nothing elsewhere.

The decision rests on a feasibility probe against the vendored jemalloc
5.3.0, recorded in the S3 design: the public arena lookup takes a global
mutex, an arena flag without an explicit tcache misattributes most blocks, and
explicit arenas with explicit tcaches misattributed none of 1.6 million
cross-thread frees. Per alloc/free pair over plain jemalloc, the probe measured
+349 instructions for the current provider, +196 for a slimmed index and +221
for origin arenas, and +205, +136 and +73 cycles. Under eight threads the
slimmed index used 2.9 times its single-thread CPU and origin arenas 1.13
times. The arena cut is chosen for its cycles, its lack of shared state and
its deletion of the index, not for an instruction win over a slimmer index.
ADR 0052's matched comparison on committed source remains the acceptance
measurement.

## Measured (implementation)

Release build, jemalloc backend, interleaved repeats on a loaded host,
`instructions:u` and cycles, against the previous index:

- Alloc/free pair, scheduler thread with caches: +9 percent instructions,
  -58 percent cycles; eight threads: +5 percent, -88 percent.
- Pair on a thread without caches (Tokio worker, thread home): +6.6 percent
  instructions, -2 percent cycles; eight such threads: +2.7 percent, -73
  percent.
- Free of a block with no scope (host): -20 percent instructions, -51 percent
  cycles.
- Large-block growth through the global allocator on one origin from several
  threads is slower in cycles (+100 percent over a 44 million cycle row)
  because the threads of one origin share one arena.

## Consequences

- A gen_server call needs two slots and no settlement on one owner. Slot,
  context-switch, settlement, Fragment-detach and malloc counts become laws.
- Settlement stays as the fallback for every shape outside the envelope; the
  commit functions are shared, so there is one implementation per effect.
- `erlang:memory` stays exact for every embedder that installs `Allocator`,
  whatever its backend; only the jemalloc backend drops the shared index.
- Simultaneously live VMs per process gain a hard bound from jemalloc's arena
  limit; VM creation over a process lifetime does not.
- Explicit tcaches can retain more freed memory per thread than the
  automatic tcache until their scheduler parks.
- The dreamvm-alloc tests, `memory_query_parity` and `fragment_origin_custody`
  run against both the jemalloc provider and a system-backed provider.
- Follow-on candidates, not decided here: cross-owner effects inline,
  pid-embedding alias references, and adopting the copy scratch in map
  construction.
