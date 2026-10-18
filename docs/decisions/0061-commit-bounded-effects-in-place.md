# 0061: Commit bounded effects in place and derive allocation origin from placement

Status: Proposed
Date: 2026-10-18

Amends: ADR 0052 (the origin index and the "does not reopen ... allocator
arenas" sentence). Clarifies: ADR 0043 (owner-local arrival and
prevalidate-then-commit) and ADR 0051 (single-copy same-owner delivery under
heap-copy-only Fragment installation). Production replacement follows ADRs
0048 and 0051.

Relates to: ADR 0009 (unsafe paths), ADR 0041 (term ownership), ADR 0045
(Rust and BEAM share one process), ADR 0049 (B5), ADR 0059 (run lease
custody), ADR 0060 (slot-scoped storage), the
[runtime operation costs](../design/runtime-operation-costs.md) boundaries,
and the [S3 design](../design/s3-effects-commit-in-place.md).

## Context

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

`InterpError` is at most 64 bytes, fixed by a `const` assertion. A completion,
pending send or settlement holder lives in storage the boxed task already
owns, and the stop carries a token. Settlement helpers take holders by
reference. The task is boxed where it is built. Mutually exclusive settlement
holders share one slot once a corpus-wide assertion proves the exclusivity.

### Allocation origin comes from placement (amends ADR 0052)

For the jemalloc backend, replace "a safe sharded index keyed only by object
address" with placement-derived origin:

- Each VM origin (VM and category) owns one explicit jemalloc arena, created
  with its own extent hooks. The hooks wrap the default hooks: `alloc` rounds
  the request to a whole number of 2 MiB chunks at 2 MiB alignment and records
  each chunk's origin in a static chunk map; `dalloc` is absent, so extents
  are retained and a chunk never leaves its arena; a non-null `new_addr` is
  refused.
- VM allocations pass the origin's arena and an explicit per-thread tcache
  for that origin. VM frees pass the same tcache, or `MALLOCX_TCACHE_NONE`
  when none exists or after the thread's caches were destroyed. Host
  allocations and frees use the automatic arena and tcache. A tcache therefore
  holds only its own origin's blocks.
- The origin of a freed pointer is one chunk-map load; the size is the
  `Layout` that `dealloc` receives. Charges use the existing striped account,
  reached through a static origin table without a reference-count operation.
- `OriginAllocator` handles capture an origin and allocate in its arena. The
  index and its fallback are deleted.

Unchanged obligations: one exact charge of the requested layout, release on
final deallocation on any thread, during TLS teardown and after VM shutdown,
no object header, no callback that allocates or unwinds, alignment and zeroing
preserved, refusal through the fallible allocation contract, no tracking
disable, queries through the retained publication protocol, `total =
processes + system`.

New limits, stated rather than hidden:

- Explicit arenas share jemalloc's 4095-arena limit with the automatic arenas
  and are not recycled, which bounds VM creation per process (about 660 on a
  32-thread host). Exhaustion is a typed accounting error and that VM reports
  `erlang:memory` as `notsup`.
- Explicit tcaches (limit 4093) take no part in jemalloc's tcache GC; they are
  flushed when their scheduler parks and destroyed at thread exit. Exhaustion
  falls back to `MALLOCX_TCACHE_NONE`, which stays exact.
- Only the jemalloc backend observes. `System` and `mimalloc` builds install
  the plain allocator and report `erlang:memory` as `notsup`, as generic
  embedding does.
- Miri cannot execute jemalloc or the extent-hook ABI. Strict-provenance Miri
  covers the Rust side of the provider over a `cfg(miri)` chunk source; the
  FFI boundary is covered by an in-crate placement oracle (every live block's
  chunk origin equals its charged origin), conservation, cross-thread,
  teardown, exhaustion and fault tests, also run against jemalloc's debug
  build.

This replaces ADR 0052's sentence "This does not reopen object headers,
allocator arenas or a second backend" with: "This does not reopen object
headers or a second backend; allocator arenas are selected by ADR 0061 as the
origin structure of the jemalloc provider." The provider module remains the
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

## Consequences

- A gen_server call needs two slots and no settlement on one owner. Slot,
  context-switch, settlement, Fragment-detach and malloc counts become laws.
- Settlement stays as the fallback for every shape outside the envelope; the
  commit functions are shared, so there is one implementation per effect.
- `erlang:memory` stops being available in non-default allocator builds.
- VM creation per process gains a hard bound from jemalloc's arena limit.
- Explicit tcaches can retain more freed memory per thread than the
  automatic tcache until their scheduler parks.
- The dreamvm-alloc tests, `memory_query_parity` and `fragment_origin_custody`
  install the jemalloc provider instead of the system one.
- Follow-on candidates, not decided here: cross-owner effects inline,
  pid-embedding alias references, and adopting the copy scratch in map
  construction.
