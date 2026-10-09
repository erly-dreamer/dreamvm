# dreamvm-alloc

Layer: 4 (foundation above erly, with no internal runtime dependencies).

## Purpose

Observe allocation origin without changing the value that owns allocation or
final release. This foundation supplies the allocator seam required by
[ADR 0052](../decisions/0052-observe-vm-allocation-origins.md); it does not own
heaps, terms, processes, VM identity, relocation, or collection.

## Current boundary

The qualified header-free provider is selected for safe runtime integration.
The library exposes one provider without a qualification selector. The ordinary
CLI installs it around the selected allocation backend and
certifies complete contexts on the original VM account before construction.
The retained memory-query consumer requires both actual global observation and
that certification; no partial accounting makes a memory query supported.

The provider returns the exact original allocator pointer and layout. A safe
sharded index retains a dynamic atomic account through an `Arc` handle, keyed
only by allocation address. Neither keys nor metadata reconstruct a pointer.
Account and index metadata originate in Host scope; index storage uses the
System allocator explicitly. This is observer metadata, not a new owner of the
allocated runtime value.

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
the scope ends before a poll suspends. Provider index entries retain the exact
category account until final release.

An explicit global observation probe enters a fresh origin and checks the
exact requested extent of a black-boxed live allocation and its final release.
Elision or an unobserved allocator refuses capability. An unrelated positive
counter cannot certify installation. The integrating adapter separately
certifies complete allocating-context coverage. Neither certification nor
partial counters alone implement the BEAM memory query.

Allocated snapshots read categories independently and check all sums.
`system` includes atom, binary, code, ETS and other-system once;
`total = processes + system`. The selected VM query maps live requested
process blocks equally to `processes` and `processes_used`, because DREAM has
no separately reserved fixed-process pool. Atom table and exact shared name
blocks likewise supply `atom` and `atom_used`, with no separate text arena.
Vacant heap words and table capacity are not estimated deductions from live
block extents. The ordinary CLI supplies the actual global-provider capability
and complete context
certification to its original account. Embedding adapters do not gain
that capability automatically; without both proofs their query remains
`notsup`. Partial counters do not make it supported.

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

The [matched release evidence](../perf/runs/allocation-origin-cpu-2026-10-09.md)
records rejected installation candidates and the selected integrated boundary.
The unchanged CPU gate applies to the whole installed provider, not individual
container or callback improvements. Safety qualification alone never
establishes acceptable runtime overhead.

Allocator-aware buffers retain the provider that passed the actual global
probe and their original allocation origin. They use its existing backend and
counters, not a second accounting ledger. Standard-library imports retain
their allocating owner without copying or reattribution. Arbitrary System
allocation and direct charging do not substitute for this qualified seam.

ADR 0052 selects the qualified provider-owned handle seam. A real global probe must
bind its immutable handle to the exact installed provider instance. Private
allocator-aware buffers retain that provider and their original origin; its
sealed forwarding entry points use the same backend and counters without an
index entry. Opaque allocations keep the existing index. Final release needs
no TLS, and before publication handles delegate to ordinary Global. The
extension passes isolated Clippy, the actual wrapped and unwrapped allocator
laws, and pinned strict-provenance Miri, including exact-layout resize, refusal,
cross-thread final release and TLS teardown. Its direct qualification feature
is retired for safe private-buffer integration. Its isolated safety
qualification alone establishes neither CPU compliance nor memory-query
support.

Private Fragment planning, prepared-build, canonical map schedule, detach and
B5 reachability controls retain these handles. Canonical Fragment payloads and
manifests carry the same qualified custody through final release. Imported std
buffers and opaque shared backing retain their original allocation routes;
clones and imports never recharge an existing allocation. These complete joins
are part of the installed provider's unchanged CPU qualification.

The ordinary CLI installs the sole qualified provider around its chosen
backend, obtains the actual global observation probe, and certifies complete
contexts on the original account before VM construction. Scheduler siblings,
daemon future polling, cancellation and successful teardown retain that same
account. Query publication follows the ordinary retained terminal and complete
root contract. The integration remains subject to the existing provider,
shutdown, failure and pinned Observer acceptance laws.

An embedding adapter remains unsupported unless it independently supplies the
actual global-provider capability and complete context certification. No
ambient counter, library construction or imported value grants automatic
certification. Backend selection and the accounting provider remain separate:
installation does not select a different underlying allocator.

## Non-goals

- A second heap, root, value or process owner.
- Payload-size estimates, host-global totals or fabricated memory categories.
- Allocator carrier inspection or allocator policy experiments.
- File 03 process homes, resident movement or native execution policy.
