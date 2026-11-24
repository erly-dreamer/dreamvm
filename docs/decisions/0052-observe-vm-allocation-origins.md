# 0052: Observe VM allocation origins without replacing value owners

Status: Accepted for runtime integration; ordinary CLI activation implemented
Date: 2026-10-09

The CLI installs the provider. Changes to its allocation path are judged by a
matched comparison against the current code, not by a fixed overhead limit; a
change that costs no readability is worth taking even when its gain is small.

Relates to: ADRs 0008, 0009, 0041, 0048, 0049, and 0051.

## Context

Before this decision's production cut, the selected runtime reports
`error:notsup` for `erlang:memory/{0,1}` because complete allocator accounting
is absent. Occupied heap words, payload lengths, and host-global allocator
statistics cannot implement its categories.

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
Compare matched executable classes on existing BEAM workloads, with unchanged
correctness deadlines. Stop on a clear regression rather than expanding a
measurement packet. Remove this feature after ordinary activation or rejection;
it grants no new provider, heap, or root authority. The original installation, safe address-hash correction and subsequent
release qualification after Host resize forwarding cost more CPU than was
accepted (historical 2026-10-09 run evidence retained in Git history). Their
private installation features are deleted. Attribute and correct the selected callback work
before another installation qualification; do not activate the rejected cut.

The production cut joins the allocating contexts, accounting owner, retained
query, failure terminals, and public memory contract together. Do not activate
an always-running observer whose counters have no complete query consumer.
The ordinary CLI now installs the sole provider, certifies its original VM
account before construction, and supports the complete memory query. Generic
embedding retains the explicit unsupported result until its own adapter proves
actual global observation and complete original-account coverage. Integrated
file 02 acceptance still requires the unchanged correctness and CPU review.

## Provider-owned allocation handles

The indexed installation still cost more CPU than was accepted after the
receiver transaction cut. Close caller and index tuning. Qualify one narrower
extension of the same allocator boundary: private allocator-aware containers
may retain an immutable original-origin handle to the actual installed
provider. Opaque standard-library allocations continue to use its address
index. Both routes use the same inner backend and checked origin counters;
neither introduces a second accounting owner or value owner.

Bind publication of handles to an actual global allocation probe. While the
probe allocation is live, the selected provider instance must contain its
exact address, original account and requested extent. Check final retirement
before publishing an immutable provider reference. A probe through another
provider, replacement publication or missing observation refuses capability.
Before publication, container allocation delegates to ordinary Global without
direct charges. A counter, feature or direct provider call is not installation
evidence.

An observed handle captures the original origin once and retains it through
container moves and clones. Only its sealed allocator implementation calls
the provider's known-origin forwarding entry points. Return exactly the
requested extent, so the allocator trait's fitting final layout is the
original layout. Zero-sized storage charges nothing. Allocate and zeroed
allocate preserve the original backend and alignment; checked charge refusal
frees only the unpublished candidate. Growth and shrink prepare a replacement,
copy only the authorized extent and retire the original afterward. Refusal
leaves its pointer, initialized bytes and charge intact. Final release uses
the retained origin without TLS, across threads and after VM shutdown.

This extends only the private audited allocation forwarding boundary. No
unsafe enters term planning or container consumers. No raw known-origin
allocation, release, direct-charge or observation-disable API is exposed.
Container conversion must preserve the allocator handle; raw conversion into
a standard Box cannot discard custody. Source imports and shared opaque
allocations retain their existing ownership and indexed origin. A TLS request
cannot implement this contract because final release may follow TLS teardown.

Qualify the extension first behind the direct default-off
`dreamvm-alloc/origin-handles-qualification` feature, without facade forwarding
or runtime consumers. Commit source before evidence. Require actual-provider
identity and fallback checks, exact container layout conservation, refused
growth, cross-thread and TLS final release, property and fault checks, and
strict-provenance Miri on the same kernel. Delete a rejected extension; remove
the qualification feature only after those safety requirements close. This
does not reopen object headers or a second backend. ADR 0061 selects allocator
arenas as the origin structure of the jemalloc provider (see the amendment
below).

The bounded handle seam passes these isolated allocator laws and pinned
strict-provenance Miri, including the actual unwrapped-global refusal case.
Retire its direct qualification feature and select it for safe private-buffer
integration. Global installation and CPU qualification remain open.

After safety qualification, a complete private planning-buffer producer and
consumer may use these handles. Preserve all nested and escaping owners;
buffers that retain their standard allocator remain indexed. This is not a
claim that every planning allocation avoids the index. Commit the complete
consumer cut before measuring the existing matched CPU workload against the
uninstalled build. Stop on a clear
regression, delete the measurement selector, and retain explicit unsupported
memory behavior unless the complete activation cut qualifies.

The same qualified safe container seam may carry newly allocated immutable
canonical Fragment words, packed starts, segment directories, root tables,
literal-origin sidecars and manifest storage through sealing and final release.
These buffers escape planning, so their original allocator must remain with
the existing Fragment backing across sharing, cross-VM imports, cross-thread
release and VM shutdown. Genuine standard-library input buffers retain their
original storage without copying or reattribution. Private imported and
allocator-aware custody forms project the same canonical slices and establish
no second value owner, runtime selector or accounting authority.

This grants no new unsafe, backend or word-layout exception. Do not convert
allocator-aware storage into a standard Vec or Box by raw adoption. Preserve
exact-capacity checks, structural validation, fault order and allocation-free
publication. Review every constructor and final-release path, replay the
existing structural and manifest fault laws and affected strict-provenance
Miri, and prove retained backing and imported-origin conservation. The
complete runtime-context requirement still applies to global installation.

## Amendment (ADR 0061): origin from placement

The address index above is deleted as the general origin structure.
`Allocator<Jemalloc>` gives each origin its own arena and reads a block's
origin from the chunk it sits in; scheduler threads allocate in the arena
through explicit per-origin tcaches. Any other backend, and runtime threads
that did not opt in to caches, record tracked blocks in a slim sharded index:
one address hash, one shard lock, a counting filter that lets the free of an
untracked block skip the lock, and no reference-count operation. Accounting
stays exact for every backend, and the public contract (`from_allocator`,
`observe_global`, handles) is unchanged. VM creation can now fail with a typed
`OriginsExhausted` when the process has no origin slot or arena left. The
provider module is still the one audited forwarding module; its unsafe surface
grows by the jemalloc calls and extent hooks. Miri covers the Rust side over a
safe chunk-map model; the FFI boundary is covered by a placement oracle run
against jemalloc's debug build. ADR 0061 carries the limits and measurements.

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
