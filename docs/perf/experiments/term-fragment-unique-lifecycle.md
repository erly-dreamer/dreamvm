# Unique and shared Fragment lifecycle evidence

Status: implemented C1 production-owner precursor through destination
admission; the precursor remains candidate-only and the private Slice 4
RegionSet consumer is implemented in its own packet; immutable sharing and
exact full-locus shared root capabilities cover the closed local scanner
cohort, including proof-only Binary/BitBinary, Resource, and MagicRef carriers

## Outcome

The admitted local structural proof now moves into `FragmentBackingV1` and
joins an exact VM identity, one VM-wide nonzero
Fragment owner generation, one complete nonempty root group, and one real
validated external manifest. Ordinary admitted graphs keep it empty. Private
proof builders may populate it with one frozen binary owner or contained exact
Resource or MagicRef owner per object locus.
The resulting owner follows one of these consuming paths:

```text
Building -> SealedUnique -> SharedImmutableFragment -> SharedFragmentRoot
                         -> HeapCopyTransit -> replacement B5 and retirement
                         -> InTransit -> UniqueAttachmentCandidate (empty only)
```

The heap-copy branch admits the validated mixed Binary, Resource, and MagicRef
manifest and remains private and production-unreachable. The historical
`InTransit` branch requires an
empty manifest. Its `UniqueAttachmentCandidate` is intentionally not ADR 0041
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

The shared branch is also not an attachment or public term carrier. It moves
the complete backing into ordinary safe `Arc` ownership after the VM-terminal
check, and it has no transfer, attachment, mutation, or raw projection method.
Its root publication returns only a complete batch whose entries pair that
exact owner with one opaque `RootId`.

The byte and counter values below were first recorded for the tuple-and-cons
precursor. They remain historical baseline measurements. The current numeric
extension preserves those layouts and accounting fields; the full-locus and
numeric tests described below supersede the old family and compact-envelope
acceptance claims.

## Owner and generation boundary

The successful structural proof remains non-projecting. The Fragment owner
consumes it into private named backing storage. The conversion moves the
original segment and root allocations, retains full checked `SegmentId` plus
`WordOffset` identity, and revalidates every root against the retained
exact-start and shape index. No join operation exposes a segment vector,
packed root, raw coordinate, start index, or mutable word. The old 512-segment
and `2^24`-word coordinate remains only a fallible historical 5c attachment
view.
Structural seal returns its exact 592-byte report beside the proof. The caller
may record or discard that report before this join; no `Building`,
`SealedUnique`, `InTransit`, `UniqueAttachmentCandidate`, or
`SharedImmutableFragment` retains or projects it.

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
lifecycle registration and increments an exact live counter. Unique states are
move-only. An explicitly shared backing is retained only by its ordinary safe
`Arc` owners. Non-final shared drops release no manifest or registration; final
owner drop retires both exactly once. There is no live-generation registry,
hash table, or lookup path; VM-wide cursor uniqueness makes one unnecessary.

## Full-locus root identity

After the VM-wide Fragment generation is selected and before the lifecycle
registration becomes live, the join moves the complete nonempty root table
into one move-only `RootGroup`. The group and `FragmentBackingV1` remain fields
of the same private lifecycle owner
through Building, SealedUnique, InTransit, and
`UniqueAttachmentCandidate`. `SharedImmutableFragment` retains that same owner
behind one `Arc`. Neither branch can split publication from retirement.

Each owned opaque `RootId` contains one weak Fragment protocol-domain stamp,
the exact Fragment generation, and a checked nonzero root ordinal. The weak
stamp prevents control-block address reuse while an ID remains, but keeps
neither `FragmentDomainState` nor backing data alive. A same-domain ID from
another generation and an equal-generation ID from another domain both fail
before ordinal lookup. A forged ordinal fails before backing access. After
identity resolution, the canonical backing rechecks the exact retained start
and boxed-or-cons shape, so an interior or forged header cannot become a root.

Resolution borrows the durable ID and performs no weak upgrade, allocation,
lock, registry lookup, atomic operation, counter update, or reference-count
mutation. Creating or cloning a root ID is confined to the durable boundary and
does not enter process execution words. An ID alone has no resolver and grants
no backing, coordinate, word, projection, transfer, or retirement authority.
Slice 2 deliberately provides no public root carrier or projection handle.

The shared precursor keeps that separation explicit. A
`SharedFragmentRoot` contains both the exact `SharedImmutableFragment` owner
and one `RootId`. Publication reserves one vector for the complete nonempty
root count, revalidates each retained exact start and shape, and prepares every
capability privately before accounting commits. Allocation, validation,
accounting, or deterministic partial-construction failure drops the initialized
prefix and leaves the borrowed shared owner unchanged. The returned move-only
group is that same checked vector, so commit performs no second allocation.
Individual capabilities may then be cloned or dropped in any order without
splitting backing or manifest authority.

## Exact validated manifest

The admitted scanner set contains two-word cons cells, tuples whose payload is
entirely term-bearing Fragment words, exact finite floats, and canonical
signed-magnitude bignums, VM-local identities, self-describing NativeRecord,
inline or leased Binary/BitBinary windows, and exact Resource and MagicRef
shells. `fragment-word-v1` uses its
boxed and cons reference
classes for Fragment-local segment and word offsets. Numeric payload words are
scanner-owned scalar data rather than term edges. Leased Binary/BitBinary and
Resource and MagicRef loci have external owner edges in this closed cohort.

The exact manifest is an opaque move-only `LocalFragmentManifest` over a
private Binary, Resource, or MagicRef carrier. Build admission requires the
exact manifest protocol domain bound to the Fragment domain and proves a
complete bijection between
leased structural loci and manifest entries. A manifest from another
protocol domain is retired and rejected before a Fragment generation or live
registration is created. Inline and ordinary noncarrier graphs retain the empty case.

The carrier authority is limited to Binary/BitBinary, Resource, and MagicRef.
It does not authorize literal, deferred, or other owner families. Each such
family still needs its descriptor location, closed concrete lease carrier, and
one-to-one manifest seal check.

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

Load-tolerant cold-path observation records builds, seals, unique-to-shared
publications, complete shared-root batches and capabilities, transfers,
admission attempts, successful candidates, every post-registration transition
rejection class, final retirements, live registrations, and live requested
backing bytes.
Requested backing bytes are the 56-byte sealed segment records, structural word
capacity, packed two-bit start indexes, and the complete root group's retained
packed-root bytes. The matching live allocation count covers the nonempty
segment-directory box, root-table box, word `Vec` allocations, and packed-index
boxes. The group and weak stamp add no requested heap allocation. The join
derives both totals from the immutable canonical owners before it creates the
lifecycle registration. It does not retain the structural work report or
fabricate allocator metadata.

These live Fragment rows are lifecycle observations of the same physical
backing later owned by a RegionSet payload. RegionSet may compare its Fragment
row to them for equality, but adding either lifecycle row to RegionSet's total
would double count the backing.

Each counter is exact, while cross-field conservation checks require a
quiescent snapshot. Lifecycle telemetry uses relaxed atomic updates. Only
new-build admission uses the Fragment VM owner's close mutex. The fixed
telemetry is 24 `AtomicU64` values, 192 bytes on the supported 64-bit target.
Seal, share, transfer, admission, and retirement perform no registry lookup or
hash-table operation. Shared root publication uses one checked vector
allocation for the exact root count. Its two accounting updates are
transactional; exhaustion of the second rolls back the first before the
private capability batch drops.

The owner stores the real validated manifest and calls its explicit retirement
terminal from every final drop path. The following zero-carrier equations are
the original empty fixture; populated binary fixtures additionally prove exact
per-entry acquisition and release:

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
and terminal VMs. Multi-root evidence resolves tuple, cons, finite-float, and
canonical-bignum roots after the unique owner moves, rejects same-domain
cross-generation and different-domain equal-generation IDs before ordinal
lookup, rejects internal ordinal and target forgery, and proves that a stale
root ID keeps neither domain state nor backing alive. Shared-owner evidence
proves every published root carries the same exact backing plus its qualified
ID, partial publication restores the original strong-owner count, both
accounting-exhaustion branches roll back the batch, and arbitrary root clone
and drop order reaches one final retirement. The final-root test holds the
Fragment admission mutex while retirement runs, proving that teardown does not
reacquire that lock. Populated binary tests separately prove contained carrier
destruction and completion after a hostile caught payload. A valid 513-segment
proof shares and retires through the full locus;
only its historical compact 5c attachment view rejects. Compile-fail evidence
prevents safe root-ID or backing reconstruction, keeps `RootGroup` and shared
root batches move-only, consumes unique sharing, and rejects transfer or
projection from shared authority.

## Remaining production boundary

This precursor packet does not itself implement or claim:

- RegionSet storage, replacement, or teardown;
- `AttachedUnique`, attached root projection, retention, or integration;
- descriptor-bearing external references or the production `ExternalLease`
  enum;
- shared Fragment authority for remaining families, a generic owning-term
  facade, or a public projection surface;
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
mise exec -- cargo test -p dreamvm-term --release \
  --no-default-features --features term-heap-kernel-migration \
  --lib fragment_lifecycle
MIRIFLAGS=-Zmiri-strict-provenance \
  cargo +nightly-2026-01-19 miri test -p dreamvm-term --lib \
    --no-default-features --features term-heap-kernel-migration \
    execution_word::fragment_lifecycle::tests::boxed_numerics_use_the_existing_shared_owner_and_final_terminal \
    -- --exact
MIRIFLAGS=-Zmiri-strict-provenance \
  cargo +nightly-2026-01-19 miri test -p dreamvm-term --lib \
    --no-default-features --features term-heap-kernel-migration \
    execution_word::fragment_lifecycle::tests::fragment_shared_miri_partial_publication_and_final_drop_are_exact \
    -- --exact
MIRIFLAGS=-Zmiri-strict-provenance \
  cargo +nightly-2026-01-19 miri test -p dreamvm-term --lib \
    --no-default-features --features term-heap-kernel-migration \
    execution_word::fragment_lifecycle::tests::fragment_shared_miri_accounting_exhaustion_rolls_back_root_batch \
    -- --exact
```
