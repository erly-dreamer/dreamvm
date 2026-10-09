# 0052: Observe VM allocation origins without replacing value owners

Status: Proposed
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

## Proposed decision

Observe allocation origin at the application's selected allocator boundary.
The observer receives the original requested layout, actual wrapped extent,
and an originating VM/category identity from the allocation provider. It
withdraws the same charge on final deallocation, including cross-thread drops.
The charge is the provider's actual requested wrapped extent, including its
per-allocation origin header and padding, once. The original object layout is
separate diagnostic data; it is neither added to that extent nor substituted
for it. Allocator usable size and carrier slack are excluded.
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

This proposal grants no new unsafe exception and opens no tournament. A
dependency adaptation does not bypass ADR 0009 or the foundation review bar.
Review its allocator kernel, provenance, null/overflow behavior, callback
reentrancy, and teardown attribution before selecting a provider. Existing
foundation exceptions cannot be reused for this observer.

Validate nested VM/category scopes, allocation refusal, shared imports,
cross-thread final release, TLS teardown, and multiple embedded VMs against
the actual provider. Preserve the existing Observer differential and add
allocation-observed category/lifetime evidence where it does not cover them.
Measure the provider's CPU and execution-time overhead on committed source
before default activation. An unexplained regression or failure of existing
deadlines blocks activation; changing their oracles or limits is not evidence.

The production cut joins the allocating contexts, accounting owner, retained
query, failure terminals, and public memory contract together. Do not activate
an always-running observer whose counters have no complete query consumer.
Until that cut is ready, keep the current explicit unsupported result and the
existing selected C1 heap, execution-word, and root authority.

## Consequences

This supplies a concrete accounting seam that preserves opaque shared backing
and the production runtime ownership model. It requires coordinated allocator
and runtime-context work; a query-body patch cannot close it. It does not
reopen heap layout, collector policy, generated execution, or file 03.
