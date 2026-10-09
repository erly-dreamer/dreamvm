# 0052: Observe VM allocation origins without replacing value owners

Status: Accepted for runtime integration; global activation remains open
Date: 2026-10-09

Relates to: ADRs 0008, 0009, 0041, 0048, 0049, and 0051.

## Context

The selected runtime reports `error:notsup` for `erlang:memory/{0,1}`.
Complete allocator accounting is absent; occupied heap words, payload lengths,
and host-global allocator statistics cannot implement its categories.

Standard shared allocations and hash tables do not expose their complete
requested layouts. Imported `Arc<[u8]>` backing must retain its original
identity and sharing behavior. An extent API in another shared-owner library
cannot observe that existing allocation. Copying imports or replacing every
container solely for accounting would change unrelated ownership and costs.

## Decision

Observe allocation origin at the application's selected allocator boundary.
The observer receives the exact inner allocation layout and an originating
VM/category identity. It withdraws the same charge on final deallocation,
including cross-thread drops. The returned object pointer and requested layout
are unchanged. Origin metadata lives in a separate System-allocated index;
there is no object-prefix header. Charge the original requested layout once.
Observer index storage belongs to explicitly owned Host infrastructure, rather
than a second charge for the runtime object. Allocator usable size and carrier
slack are excluded.
No callback reads object bytes, relocates values, retains a process root, or
decides whether to free an allocation. Existing value owners remain the sole
owners of allocation, movement, and retirement.

One VM accounting owner supplies stable category identities. Every entry into
VM construction, loading, scheduler work, auxiliary work, and native future
polling enters its original VM scope. Named allocating owners enter process,
atom, binary, code, or ETS scopes; other VM allocation belongs to system.
Nested scopes restore the previous identity on return and unwind. A scope
ends before a future suspends and is reentered at its next poll. Scope guards
cannot migrate between threads.

Clones and imports do not recharge an existing allocation. Host allocations
made before VM admission remain host allocations; retaining them does not make
them dynamically allocated by the VM. Allocations made by runtime producers,
including unpublished candidates and shared library-owned headers, must be
observed. Origin attribution survives VM shutdown until the last charged
allocation is released, without charging a different VM that retains it.

Callbacks allocate nothing and cannot unwind. The provider must report final
deallocation during TLS teardown, preserve alignment and zeroing, and return
allocation failures through the existing fallible allocation contract. Layout
overflow cannot panic inside a global allocator. Tracker recursion may exclude
only its own explicitly owned host infrastructure, never a runtime allocation
or retirement. Tracking cannot be disabled while charged allocations exist.

Memory queries consume exact counters through the existing retained runtime
publication protocol. No partial category result or synthetic zero makes an
unsupported query succeed. `total = processes + system`; atom, binary, code,
and ETS are system subsets. All enabled runtime allocation contexts must join
before the query becomes supported.

Pinned OTP's `erts/preloaded/src/erlang.erl::au_mem_acc/3` adds the same
`eheap_alloc` block size to both processes and processes_used. Its fixed process
pools separately distinguish allocated and used blocks in `au_mem_fix/2`.
Therefore used accounting follows actual block and pool ownership, rather than
subtracting vacant words from every live heap block. Atom allocated/used
accounting likewise requires the owning atom-storage contract. Equality of two
reported values needs that ownership proof; it cannot come from an estimate.

## Activation requirements

### Narrow qualification authority

Exact observation of an opaque standard-library allocation's origin and final
release has no safe physical peer: the safe APIs of `Arc` and `HashMap` do not
expose their allocator headers or original complete allocation layouts. A
payload-size estimate or host-global allocator total does not meet the contract.
The allocator boundary itself is necessary; it does not replace a value owner
or optimize a swappable heap algorithm.

Select the qualified header-free provider in `dreamvm-alloc/src/provider.rs`
as the sole allocation-origin implementation for runtime integration. Its
layout, refusal, shared-import, cross-thread, teardown and strict-provenance
Miri evidence closes provider qualification. Retire the direct qualification
feature rather than adding a runtime provider selector. Safe origin accounts
and context wiring may now be consumed by runtime owners. This fresh narrow
amendment to ADR 0009 reuses neither the tagged-word nor B5 exception and grants
no unsafe permission elsewhere.

The provider's presence in a library is not global installation. Do not install
it as the ordinary application allocator or make memory queries supported until
the complete producer/context/query/retirement cut and CPU evidence close.

The private kernel forwards the original allocation and retains its origin in
a safe sharded index keyed only by object address. An address is never converted
back into a pointer. Metadata uses an explicit System allocator and a fixed
nonallocating hasher. Index reservation and counter admission are fallible and
complete before publication; refusal frees the unpublished candidate and
preserves existing allocations. Remove an entry before freeing its object so
address reuse cannot collide with an old charge. Counter retirement, final
account drops and inner deallocation occur outside index guards.

Tracked resize prepares a separately admitted replacement with the original
origin, copies only the authorized minimum extent, and then retires the old
allocation.
Host allocations have no origin entry; their resize forwards to the original
backend without capturing an ambient VM origin. Every refusal leaves the
original pointer, bytes and charge unchanged. Safe
code owns origin registration, scoped restoration and counter publication.
Review layout arithmetic, alignment, zeroing, pointer provenance, null and
overflow propagation, and exactly-once release.
Use immutable one-time tracker publication; omit tracker replacement and
tracking-disable APIs. Callback execution must neither allocate nor retire
charged runtime owners. Scope admission must not allocate.

Preserve qualification coverage with Miri, property and injected-fault CI,
shared-import conservation, cross-thread release and TLS teardown. The tests
exercise the actual allocator boundary, rather than simulating byte counters.
No representation tournament or heap-density comparison is opened. Delete a
rejected mechanism; source history retains the attempt. Commit the complete
integration source before overhead measurement. The selected library has one
provider and no qualification selector. Its unchanged correctness evidence
must remain green as the runtime joins are added.

Validate nested VM/category scopes, allocation refusal, shared imports,
cross-thread final release, TLS teardown, and multiple embedded VMs against
the actual provider. Preserve the existing Observer differential and add
allocation-observed category/lifetime evidence where it does not cover them.
Measure the provider's CPU and execution-time overhead on committed source
before default activation. An unexplained regression or failure of existing
deadlines blocks activation; changing their oracles or limits is not evidence.

A private direct CLI default-off installation may wrap this same provider
around the existing allocator backend to measure that join. It does not
certify context coverage or enable memory queries.
Compare matched executable classes on existing BEAM workloads, with a bounded
CPU acceptance threshold of at most five percent overhead and unchanged
correctness deadlines. Stop on a clear regression rather than expanding a
measurement packet. Remove this feature after ordinary activation or rejection;
it grants no new provider, heap, or root authority. The original installation, safe address-hash correction and subsequent
release qualification after Host resize forwarding [miss this CPU gate](../perf/runs/allocation-origin-cpu-2026-10-09.md). Their
private installation features are deleted. Attribute and correct the selected callback work
before another installation qualification; do not activate the rejected cut.

The production cut joins the allocating contexts, accounting owner, retained
query, failure terminals, and public memory contract together. Do not activate
an always-running observer whose counters have no complete query consumer.
Until that cut is ready, keep the current explicit unsupported result and the
existing selected C1 heap, execution-word, and root authority.

## Bounded flat address-index qualification

The rejected account-group substitutions do not close the CPU gate. Existing
provider profiles attribute substantial work to index admission and removal.
Qualify one safe container substitution with the original per-entry account
lifetime: a private flat System-allocated vector stores complete address keys,
original account handles and requested extents. Use checked power-of-two growth,
half-load admission, bounded linear probing and circular backshift removal.
This replaces the address map; it introduces no grouped account, origin slot,
borrowed TLS contract, backend restriction or second provider.

Use the existing address mixer once per operation, with independent shard and
bucket bits. Complete-key equality resolves collisions. Initialize replacement
metadata before moving any original entry or charging a candidate. Growth
refusal leaves every original entry intact. Rehash moves handles without
cloning or retiring them. Checked charge precedes infallible publication.
Remove the exact entry and return its original handle for off-guard counter
withdrawal and account retirement. Metadata uses System directly and cannot
invoke a runtime callback. No object pointer is reconstructed or dereferenced.

The half-load rule is private qualification metadata policy, not a heap-growth
or VM allocator change. Check all capacity and layout arithmetic; introduce
no arbitrary numerical cap or silently untracked allocation. Prove collision,
wraparound deletion, growth and unchanged account custody with one focused
metadata law, alongside existing actual-provider refusal, resize, sharing,
cross-thread and TLS evidence. This grants no new unsafe permission.

Commit source before the same bounded direct CLI CPU qualification, retaining
the original runtime scopes and backend. The five percent gate, correctness
deadlines and stop condition remain unchanged. A rejected result deletes the
flat table and private installation feature, restoring the qualified address
map. Retain concise results and source history; no wider census or test packet
is opened. Ordinary observation and memory-query activation remain closed.

## Rejected header mechanism

The first qualification kernel prepends an origin header. Strict-provenance
Miri rejects its backward projection after a standard container narrows the
returned pointer's borrow permission to the object. Address subtraction does
not restore permission to access the prefix. Delete that mechanism; the index
correction returns the complete original inner allocation unchanged. This
finding does not justify weakening Miri or reconstructing pointer provenance
from an exposed address.

## Consequences

This defines a concrete accounting seam that preserves opaque shared backing
and the production runtime ownership model. It requires coordinated allocator
and runtime-context work; a query-body patch cannot close it. It does not
reopen heap layout, collector policy, generated execution, or file 03.
