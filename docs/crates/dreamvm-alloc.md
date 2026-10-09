# dreamvm-alloc

Layer: 4 (foundation above erly, with no internal runtime dependencies).

## Purpose

Observe allocation origin without changing the value that owns allocation or
final release. This foundation supplies the allocator seam required by
[ADR 0052](../decisions/0052-observe-vm-allocation-origins.md); it does not own
heaps, terms, processes, VM identity, relocation, or collection.

## Current boundary

Provider qualification is authorized. Production selection and the complete
memory-query cut are open. The default crate exposes no allocation observer.
The direct, default-off `allocation-origin-qualification` feature exposes only
the candidate and its proof surface. No facade forwarding or runtime consumer
may enable it before selection.

The candidate returns the exact original allocator pointer and layout. A safe
sharded index retains a dynamic atomic account through an `Arc` handle, keyed
only by allocation address. Neither keys nor metadata reconstruct a pointer.
Account and index metadata originate in Host scope; index storage uses the
System allocator explicitly. This is observer metadata, not a new owner of the
allocated runtime value.

One private `provider.rs` contains the audited allocation forwarding kernel.
All other code is safe. Charge the original requested extent once, without a
prefix header, allocator usable size or carrier slack. Final release uses the
original origin across threads and after VM shutdown. Clones and imports add no
new charge; pre-admission host backing remains host origin.

Fallible index reservation and checked charge admission precede publication.
Refusal releases only the unpublished candidate. Remove the exact index entry
before freeing its object; retire its account outside all index guards. Resize
prepares a replacement under the original origin and preserves the old pointer,
bytes and charge on every refusal. There is no arbitrary callback or reset API.

Origin registration and nested scoped entry cannot replace existing VM
identity. Guards restore the previous scope on return and unwind, are bound to
one thread, and end before asynchronous suspension. Scope admission allocates
nothing. Tracker publication is immutable and one-time; there is no reset or
tracking-disable operation. Callbacks allocate nothing and do not unwind or
retire charged runtime owners.

## Qualification and activation

The actual provider must preserve null, overflow, zeroing, alignment, realloc,
provenance and final-release contracts under Miri, property and injected-fault
checks. Include cross-thread final release, shared-import conservation and TLS
teardown. Keep tests beside the owning code and run this feature directly.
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
