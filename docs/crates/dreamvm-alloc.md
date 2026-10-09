# dreamvm-alloc

Layer: 4 (foundation above erly, with no internal runtime dependencies).

## Purpose

Observe allocation origin without changing the value that owns allocation or
final release. This foundation supplies the allocator seam required by
[ADR 0052](../decisions/0052-observe-vm-allocation-origins.md); it does not own
heaps, terms, processes, VM identity, relocation, or collection.

## Current boundary

The qualified header-free provider is selected for safe runtime integration.
The library exposes one provider without a qualification selector. Global
application installation and the complete memory-query cut remain open; no
partial accounting makes a memory query supported.

The dense-slot qualification returns the exact original allocator pointer and
layout. One safe address map records requested extents and private accounting
slot coordinates. Each shard's dense System-allocated vector retains one
original account per active group. The Account owns its slot lease until the
last strong handle retires, so surviving entries cannot observe slot reuse.
Slots identify accounting metadata only; neither they nor object address keys
reconstruct pointers or confer VM identity or runtime value ownership.

Cold slot registration admits return-link storage before account publication.
Final lease return allocates nothing and consults no TLS. Existing infallible
account construction uses the allocation-failure terminal on metadata refusal.
Sequential account churn reuses slots; concurrent demand leaves high-water
vector metadata. Dense growth, entry reservation and checked admission precede
publication. Sealed byte withdrawal and group counting occur under the original
shard lock; final account drop, slot return and backend free stay outside it.

Borrowed origin capture supports only the sealed System, `backend-jemalloc`
and `backend-mimalloc` backends, which cannot reenter Rust accounting scopes.
This qualification excludes arbitrary callback-bearing allocators explicitly.
It installs no ordinary observer and enables no memory query. Rejection deletes
the dense metadata, slot leases and restriction under ADR 0052.

The index uses the same deterministic address-mixing function for shard
selection and map hashing. Its keys come from the allocator, not user-selected
protocol input, so cryptographic hashing is unnecessary. Collisions still
compare the complete address key; mixing grants no pointer provenance.
Final release uses one atomic subtraction after
exact entry withdrawal. The returned previous extent detects an internal
underflow and aborts; no valid release can subtract an uncharged extent.
Allocation still uses checked admission before publishing a charge.

Tracked resize admits a separate replacement before retiring its original
allocation. Host allocations have no origin entry and delegate resize to the
inner allocator, preserving Host attribution even inside a VM scope. Backend
refusal leaves the original pointer and initialized bytes intact.

The compact origin-capture and checked-counter leaves expose their bodies to
the executable crate that monomorphizes the allocator. This permits ordinary
compiler inlining at the profiled callback boundary without forcing inlining
of the mutex and hash-map index operations. It changes no attribution, refusal
or lifetime rule and establishes no measured performance gain.

One private `provider.rs` contains the audited allocation forwarding kernel.
All other code is safe. Charge the original requested extent once, without a
prefix header, allocator usable size or carrier slack. Final release uses the
original origin across threads and after VM shutdown. Clones and imports add no
new charge; pre-admission host backing remains host origin.

Fallible index reservation and checked charge admission precede publication.
Refusal releases only the unpublished candidate. Remove the exact index entry
before freeing its object; retire its account outside all index guards. Tracked
resize prepares a replacement under the original origin and preserves the old
pointer, bytes and charge on every refusal. There is no arbitrary callback or
reset API.

Origin registration and nested scoped entry cannot replace existing VM
identity. Guards restore the previous scope on return and unwind, are bound to
one thread, and end before asynchronous suspension. Scope admission allocates
nothing. Tracker publication is immutable and one-time; there is no reset or
tracking-disable operation. Callbacks allocate nothing and do not unwind or
retire charged runtime owners.

## Accounting and scoped contexts

A VM supplies one `VmAccounting` owner; it does not replace VM identity.
Processes, atom, binary, code, ETS and other-system accounts retain exact live
requested extents. Accounts and their context metadata are constructed in
explicit Host scope. Captured contexts retain the same owner and category
across threads and shutdown. Synchronous entry and original pinned-future
polling restore the preceding context on return or unwind, without allocation;
the scope ends before a poll suspends. Provider groups retain the exact
category account until their final entry releases.

An explicit global observation probe enters a fresh origin and checks the
exact requested extent of a black-boxed live allocation and its final release.
Elision or an unobserved allocator refuses capability. An unrelated positive
counter cannot certify installation. The integrating adapter separately
certifies complete allocating-context coverage. Neither certification nor
partial counters alone implement the BEAM memory query.

Allocated snapshots read categories independently and check all sums.
`system` includes atom, binary, code, ETS and other-system once;
`total = processes + system`. Used process and atom extents are not exposed:
their actual block and pool ownership remains a required integration proof.
There is no estimated occupied-word deduction or fabricated used value.

## Qualification and activation

The actual provider must preserve null, overflow, zeroing, alignment, realloc,
provenance and final-release contracts under Miri, property and injected-fault
checks. Include cross-thread final release, shared-import conservation and TLS
teardown. Keep tests beside the owning code and run the crate directly.
Reject and delete a nonconforming candidate.

Commit candidate source before measuring overhead. Default activation requires
the complete VM/category scopes, safe accounting owner, retained memory-query
consumer, shutdown/failure terminals, pinned Observer behavior and CPU overhead
review selected by ADR 0052. Passing provider tests alone closes none of those
runtime joins.

## Non-goals

- A second heap, root, value or process owner.
- Payload-size estimates, host-global totals or fabricated memory categories.
- Allocator carrier inspection or allocator policy experiments.
- File 03 process homes, resident movement or native execution policy.
