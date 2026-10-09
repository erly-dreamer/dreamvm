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
block extents. This implemented query remains unavailable on ordinary runtime
paths until the actual global provider and allocating contexts are qualified;
partial counters do not make it supported.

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

The selected index still fails the unchanged CPU gate after the complete
receiver Fragment import cut. The [matched release evidence](../perf/runs/allocation-origin-cpu-2026-10-09.md)
keeps ordinary installation closed. Further activation work needs a qualified
architectural reduction of observation cost. Close the current series of
caller and index variants. A reusable planning workspace requires its complete consumer,
source-lifetime, refusal and retained-capacity contract before implementation.
Certification follows the complete qualified production join.

An allocator handle carried by private planning containers is not a qualified
replacement for this boundary. `allocator-api2::Global` still forwards through
the installed observer and its address index. `System` bypasses that observer;
directly charging those buffers would require a new coordinated accounting
contract, not an unobserved second ledger. Nested descriptor payloads and
escaping standard-library owners also prevent a partial container migration
from proving complete accounting. Do not open that implementation as another
variant of the rejected installation.

ADR 0052 selects the qualified provider-owned handle seam. A real global probe must
bind its immutable handle to the exact installed provider instance. Private
allocator-aware buffers retain that provider and their original origin; its
sealed forwarding entry points use the same backend and counters without an
index entry. Opaque allocations keep the existing index. Final release needs
no TLS, and before publication handles delegate to ordinary Global. The
extension passes isolated Clippy, the actual wrapped and unwrapped allocator
laws, and pinned strict-provenance Miri, including exact-layout resize, refusal,
cross-thread final release and TLS teardown. Its direct qualification feature
is retired for safe private-buffer integration. It establishes no CPU
benefit or ordinary memory-query support.

The complete private Fragment planning, prepared-build, canonical map
schedule, detach and B5 reachability controls retain these handles, but their
matched installation still fails the unchanged CPU bound. Its private
CLI installation feature is deleted. Keep the same provider and exact origin
contract while resolving a complete remaining control-buffer boundary; do not
infer activation from the seam's safety qualification.

The ordinary CLI must install the qualified provider around its actual chosen
backend, obtain the real global observation probe, and certify complete
contexts on the original account supplied during VM construction. Its daemon
future polling, cancellation and successful runtime teardown retain that same
account. These context joins do not qualify provider CPU cost or authorize
certification before installation and complete coverage.

## Non-goals

- A second heap, root, value or process owner.
- Payload-size estimates, host-global totals or fabricated memory categories.
- Allocator carrier inspection or allocator policy experiments.
- File 03 process homes, resident movement or native execution policy.
