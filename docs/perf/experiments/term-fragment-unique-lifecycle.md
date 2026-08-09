# Unique Fragment lifecycle evidence

Status: implemented C1 production-owner precursor through destination
admission; the precursor remains candidate-only and the private Slice 4
RegionSet consumer is implemented in its own packet

## Outcome

The tuple and cons structural proof now moves into
`CompactTupleConsBackingV1` and joins an exact VM identity, one VM-wide nonzero
Fragment owner generation, one complete nonempty root group, and one real
external manifest.
The resulting owner follows this consuming path:

```text
Building -> SealedUnique -> InTransit -> UniqueAttachmentCandidate
```

`UniqueAttachmentCandidate` is intentionally not ADR 0041
`AttachedUnique`. It proves that one in-transit owner, transfer ticket, and
observed destination claim agree. It reserves no RegionSet slot, exposes no
root or word projection, and grants no integration authority. The private
Slice 4 RegionSet packet now consumes it in the same transaction that installs
the backing plus manifest and mints the exact slot, generation, epoch, and
root receipt.

[ADR 0041](../../decisions/0041-separate-execution-words-from-term-ownership.md)
defines real attachment as that RegionSet installation. The
[term and heap migration design](../../design/term/term-heap-kernel-migration.md)
keeps production and mailbox attachment closed until the later holder, trace,
quiescence, retirement, and reuse joins exist.

## Owner and generation boundary

The successful structural proof remains non-projecting. The Fragment owner
consumes it into private named backing storage. The conversion moves the
original segment and root allocations, enforces at most 512 dense segments and
at most `2^24` words per segment, and revalidates every root against the
retained exact-start and shape index. No join operation exposes a segment
vector, packed root, raw coordinate, start index, or mutable word.
Structural seal returns its exact 592-byte report beside the proof. The caller
may record or discard that report before this join; no `Building`,
`SealedUnique`, `InTransit`, or `UniqueAttachmentCandidate` retains or projects
it.

Each VM identity domain owns one nonwrapping Fragment-generation cursor.
Several Fragment protocol domains may bind different manifest protocol
domains to the same VM, but they still draw from that one cursor. Therefore
the ADR identity pair of VM plus Fragment generation cannot collide merely
because runtime assembly accidentally created more than one protocol handle.
VM terminalization and generation exhaustion at build admission reject before
registration. Terminalization after Building creation rejects seal publication
and retires the registered owner.

One non-cloneable `FragmentVmOwner` controls new admission for its protocol
domain. Closing it prevents new manifests and builds while existing owners
retain ordinary terminal behavior. Every successful build owns one RAII
lifecycle registration and increments an exact live counter. Final owner drop
retires it exactly once. There is no live-generation registry, hash table, or
lookup path; VM-wide cursor uniqueness makes one unnecessary.

## Compact root identity

After the VM-wide Fragment generation is selected and before the lifecycle
registration becomes live, the join moves the complete nonempty root table
into one move-only `RootGroup`. The group and
`CompactTupleConsBackingV1` remain fields of the same private lifecycle owner
through Building, SealedUnique, InTransit, and
`UniqueAttachmentCandidate`. They cannot split publication or retirement.

Each owned opaque `RootId` contains one weak Fragment protocol-domain stamp,
the exact Fragment generation, and a checked nonzero root ordinal. The weak
stamp prevents control-block address reuse while an ID remains, but keeps
neither `FragmentDomainState` nor backing data alive. A same-domain ID from
another generation and an equal-generation ID from another domain both fail
before ordinal lookup. A forged ordinal fails before backing access. After
identity resolution, the compact backing rechecks the exact retained start and
boxed-or-cons shape, so an interior or forged header cannot become a root.

Resolution borrows the durable ID and performs no weak upgrade, allocation,
lock, registry lookup, atomic operation, counter update, or reference-count
mutation. Creating or cloning a root ID is confined to the durable boundary and
does not enter process execution words. An ID alone has no resolver and grants
no backing, coordinate, word, projection, transfer, or retirement authority.
Slice 2 deliberately provides no public root carrier or projection handle.

## Exact empty manifest

The admitted scanner set contains only two-word cons cells and tuples whose
payload is entirely term-bearing Fragment words. `fragment-word-v1` uses its
boxed and cons reference classes for Fragment-local segment and word offsets.
This family has no owner-descriptor position and therefore no external lease
edge.

The exact manifest is still present. Its carrier type is
`ExternalManifest<Infallible>`, which cannot acquire an entry in safe Rust.
Build admission also requires the exact manifest protocol domain bound to the
Fragment domain and checks that the manifest is empty. A manifest from another
protocol domain is retired and rejected before a Fragment generation or live
registration is created. Compile-time evidence rejects substituting a
carrier-capable manifest.

This zero-entry contract is limited to the tuple and cons scanner family. It
does not authorize binary, resource, magic, identity, literal, deferred, or
other object layouts. Each such family still needs its descriptor location,
closed concrete lease carrier, and one-to-one manifest seal check.

## Destination admission

Unique transfer binds a source VM, Fragment generation, manifest generation,
and intended destination claim. The destination claim carries a VM identity,
nonzero destination generation, and nonzero replacement epoch. It is metadata,
not authority.

Admission consumes `InTransit` and validates:

- the presented source VM against the owner and original ticket;
- the exact Fragment and manifest generations;
- the presented destination against the transfer-bound destination; and
- the observed VM, generation, and epoch against that destination.

Every rejection consumes and retires the owner. Success produces one move-only
`UniqueAttachmentCandidate`. Rust move checking prevents a second transfer,
admission, or candidate retirement from the same authority.

Admission cannot close a time-of-check to time-of-use window because it has no
RegionSet authority. Live destination state may change immediately after the
check. The Slice 4 installer revalidates generation and epoch under the live
publication guard, prepares one closed backing-plus-manifest payload, publishes
it, and consumes the candidate before it names the result `AttachedUnique`.

## Accounting and failure law

Load-tolerant cold-path observation records builds, seals, transfers,
admission attempts,
successful candidates, every post-registration transition rejection class,
final retirements, live registrations, and live requested backing bytes.
Requested backing bytes are the 56-byte sealed segment records, structural word
capacity, packed two-bit start indexes, and the complete root group's retained
packed-root bytes. The matching live allocation count covers the nonempty
segment-directory box, root-table box, word `Vec` allocations, and packed-index
boxes. The group and weak stamp add no requested heap allocation. The join
derives both totals from the immutable compact owners before it creates the
lifecycle registration. It does not retain the structural work report or
fabricate allocator metadata.

These live Fragment rows are lifecycle observations of the same physical
backing later owned by a RegionSet payload. RegionSet may compare its Fragment
row to them for equality, but adding either lifecycle row to RegionSet's total
would double count the backing.

Each counter is exact, while cross-field conservation checks require a
quiescent snapshot. Lifecycle telemetry uses relaxed atomic updates. Only
new-build admission uses the Fragment VM owner's close mutex. The fixed
telemetry is twenty `AtomicU64` values, 160 bytes on the supported 64-bit
target. Seal, transfer, admission, and retirement perform no registry lookup,
hash-table operation, or allocation for accounting.

The owner stores the real empty manifest and calls its explicit retirement
terminal from every final drop path. Tests establish:

```text
live registrations after final drop = 0
live backing requested bytes after final drop = 0
live backing requested allocations after final drop = 0
Fragment retirements = successful builds whose final owner ended
manifest acquired carriers = 0
manifest released carriers = 0
manifest retired generations = terminal Fragment lineages
payload words copied = 0
references swizzled = 0
```

Drop probes prove that structural backing storage remains live after the report
leaves scope and disappears on build rejection, transfer rejection, admission
rejection, explicit retirement, and ordinary final drop. A thread-local
test-only fault immediately after the unpublished owner joins its manifest,
structural storage, and live registration proves that unwinding retires all
three exactly once after the separate report is gone, without a production
branch or field. Negative cases cover manifest-domain mismatch, VM
mismatch, Fragment-generation mismatch, manifest-generation mismatch,
destination-generation mismatch, destination-epoch mismatch, closed domains,
and terminal VMs. Multi-root evidence resolves tuple and cons roots after the
unique owner moves, rejects same-domain cross-generation and different-domain
equal-generation IDs before ordinal lookup, rejects internal ordinal and target
forgery, and proves that a stale root ID keeps neither domain state nor backing
alive. A 513-segment structurally valid proof consumes both proof and manifest
with no lifecycle registration. Compile-fail evidence prevents safe root-ID or
compact-backing reconstruction and keeps `RootGroup` move-only.

## Remaining production boundary

This precursor packet does not itself implement or claim:

- RegionSet storage, replacement, or teardown;
- `AttachedUnique`, attached root projection, retention, or integration;
- descriptor-bearing external references or the production `ExternalLease`
  enum;
- shared Fragment authority;
- process mailbox, signal, `DetachedTerm`, or `OwnedTerm` conversion;
- arbitrary detached graphs, persistent maps, carrier placement, or GC policy;
  or
- unsafe storage backends.

The [RegionSet packet](term-region-set-layout.md) consumes
`UniqueAttachmentCandidate` rather than recovering backing storage through a
parallel carrier. It publishes the complete backing and manifest payload,
revalidates destination generation and epoch inside that transaction, and
preserves the same registration and manifest terminal law when installation
fails. That private proof does not widen this precursor's authority or open a
production carrier.

## Focused verification

```console
mise exec -- cargo test -p dreamvm-term \
  --no-default-features --features term-heap-kernel-migration \
  --lib fragment_lifecycle
mise exec -- cargo test -p dreamvm-term \
  --no-default-features --features term-heap-kernel-migration \
  --test fragment_lifecycle_ui
mise exec -- cargo clippy -p dreamvm-term \
  --no-default-features --features term-heap-kernel-migration \
  --lib --tests -- -D warnings
```
