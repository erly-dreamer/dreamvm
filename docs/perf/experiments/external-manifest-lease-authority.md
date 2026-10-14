# External manifest lease authority

Status: historical protocol evidence. Production retains concrete manifest
acquisition, sealing, borrowing and retirement. Unused attachment, partition
and reacquisition APIs are removed; conservation counters run only in tests.
The protocol and layout measurements below describe the earlier experiment.

## Outcome

`dreamvm-term::external_manifest` now provides the reusable consuming lifetime
protocol required by the selected non-owning external word. It makes carrier
ownership unique in the Rust type system, releases partial and terminal owners
through ordinary typed `Drop`, binds manifests and attachment tables to one VM
protocol domain, and implements the selected table-wide nonzero epoch rule.

This is not a `RegionSet`, fragment storage implementation, root inventory, or
complete Unique/Shared fragment state machine. It deliberately remains below
those higher-layer owners and is not used by production `Term` constructors.
That boundary keeps the nucleus reusable without claiming that external-word
dereferencing or fragment integration is ready.

## Layer split

The owner-agnostic protocol belongs in layer-4 `dreamvm-term`, the lowest layer
shared by all concrete carrier families. It is generic over `L` and contains no
boxed release callback, trait-object release operation, or `Clone` bound.

Concrete adapters remain with their existing lifetime owners:

- retained binary storage, legacy `ResourceRef`, and `MagicPayload` adapters
  can live in `dreamvm-term`;
- exact literal-generation leases belong in `dreamvm-ir` and
  `dreamvm-code-server`;
- fragment storage, complete root and interior-edge scans, irreversible
  Unique/Shared policy, and attachment storage pairing belong in
  `dreamvm-gc` and `dreamvm-process`; and
- native resource adapters must retain and drop their normal allocation or
  type lease. The manifest must never call force-close or a finalizer.

`ManifestAuthorityLocation::Standalone` and `Attached` name carrier location
only.
They are not aliases for fragment `Unique`, `Shared`, or `AttachedShared`.
A higher fragment owner must hide the table and require a non-cloneable unique
capability before it calls segment or integration partitioning. Once that
higher owner becomes shared, it must never expose those operations.

## Consuming ownership protocol

The successful authority path is:

```text
VM domain -> ManifestBuilder<L> -> ExternalManifest<L>
          -> ExternalAttachmentTable<L> slot -> retire or close
```

Every authority-changing operation consumes its input. No builder, manifest,
quiescence capability, or VM owner implements `Clone`. A compile-fail doctest
proves that a manifest cannot be used after transfer. Refused builder admission
returns the carrier that never entered the manifest. Invalid partition plans
return the unchanged source manifest.

A partition plan names one exact manifest generation and classifies every
entry once. Validation rejects incomplete, duplicate, wrong-generation,
unknown, or segment-inconsistent input before moving a carrier. Successful
partitioning physically moves kept entries into the replacement authority and
drops the dead batch before returning.

One entry represents one descriptor edge. A payload referenced from two
segments therefore has two independently acquired carriers with the same
concrete owner generation. The proof uses two real `BinaryStorage` carriers
over one retained root. Segment adoption releases one carrier while the root
stays alive through the retained carrier, then final table close drops the root
exactly once.

Cross-VM attachment fails and returns the intact source. Destination transfer
is explicit through `reacquire_for`: a concrete factory borrows each source
carrier and constructs the destination carrier and metadata. The generic API
does not infer sharing from `L: Clone`. If the factory fails partway, the
destination builder drops its acquired prefix while the complete source
authority is returned for retry.

## Unwind and release law

Carrier destruction always follows normal Rust field drop. The protocol does
not invoke `ResourceRef::close`, native finalizers, or any carrier-specific
callback. Tests wrap the real term-layer carrier shapes:

- `BinaryStorage::native_resource` over a counted closed allocation manifest;
- `ResourceRef` over an `ErasedResource` whose force-close calls are observed;
  and
- `MagicPayload` over a counted opaque program.

The tests cover explicit retirement, bounded builder refusal, builder panic,
partial destination-factory failure, dead-entry partition, process table
close, and VM admission teardown. Dropping the VM protocol owner does not drain
existing owners. It terminalizes admission, after which the retained process
table closes and releases its carriers. Every underlying owner drops once and
resource force-close remains zero.

Concrete carrier destructors must not unwind. The real `Arc`-backed term
carriers satisfy that ordinary Rust invariant. Both kept and released
partition sides become tracked batches before either side can drop, so an
unwind from surrounding construction or transfer still follows the same
accounting path. A carrier destructor that itself panics cannot guarantee
completion telemetry, and a second panic during unwinding may abort the
process.

Production counters state this family-level law:

```text
acquired = released + outstanding
```

`ownership_transitions` is separate cumulative telemetry. Seal, attachment,
and partition can each count the same entry, so it is intentionally not part
of the conservation equation. Tests require zero outstanding carriers after
all terminal owners drop.

Aggregate family counters cannot prove that one owner generation did not leak
while another released twice. The focused test therefore keeps a bounded
external drop handle for each real carrier kind and exact owner generation. It
checks every handle independently. Production does not retain an unbounded
per-generation map.

## Attachment epoch

The table starts at epoch one. Adding a never-used owner slot does not change
that epoch. Every quiescent replacement, segment partition, integration
partition, or vacant-slot reuse consumes a stopped-scan capability for one
exact table generation and epoch, then advances the one global nonzero epoch.
This invalidates every older access ticket and quiescence capability.

A stopped scan records external word edges only after a higher layer stops the
process. Calling `complete` asserts that the higher owner visited its full root
and mutable-interior inventory. The term layer does not own or simulate that
inventory. A reported live edge refuses quiescence. Slot reuse is possible only
with a consuming proof for the vacant slot.

When the current epoch is `u64::MAX`, replacement returns `EpochExhausted`,
marks all later replacement terminal, and leaves the old owner, supplied
replacement, and epoch unchanged. A later attempt returns
`ReplacementTerminal`. This matches the selected external-word proof and never
wraps an absent in-word generation.

## Cost boundary

The protocol domain stores a fixed twenty `AtomicU64` counters plus a
saturation flag, 168 bytes on the supported 64-bit target. A unit test pins
that layout. Lifecycle operations issue relaxed atomic updates for successful
acquisition, batched family release, and selected state transitions. Empty
families and zero-entry transitions perform no update, which a test-only
operation observer verifies. Snapshotting reads the fixed counter set.
Saturation makes aggregate conservation explicitly inconclusive and never
wraps a count.

The supported 64-bit build reports these carrier-independent requested sizes.
They are Rust layout observations, not stable ABI commitments:

| Item | Requested size |
| --- | ---: |
| Empty `ExternalManifest<()>` owner | 48 B |
| Empty `ExternalAttachmentTable<()>` owner | 56 B |
| Encoded `ExternalOwnerSlot` | 4 B |
| `ManifestLeaseMetadata` | 16 B |
| `LeaseEntry<()>`, identity plus metadata and padding | 24 B |
| One `Option<ExternalManifest<()>>` table slot | 48 B |

The empty table has no slot-vector allocation, but its 56-byte owner must not
be embedded eagerly in every process. That would request about 53.4 MiB per
million processes before allocator effects. The process layer must select a
lazy cold sidecar, sparse extension, or similarly measured design so a process
that never sees an external attachment does not pay the table size. Each
occupied slot owns its manifest's vector separately in this nucleus. Higher
process integration should also measure whether co-locating slot and entry
storage reduces real process-density cost before it selects a final attachment
layout.

This cost exists only at external manifest construction, transfer, partition,
and retirement boundaries. The ordinary direct process-word path contains no
manifest lookup, universal refcount, dynamic dispatch, or counter statement.
Future external projection may consult an attachment table only after the
external primary tag has already selected that cold path.

## Verification

Run the focused unit and consuming-API checks with:

```console
cargo test -p dreamvm-term external_manifest
cargo test -p dreamvm-term --doc external_manifest
```

The focused proof covers real binary, resource, and magic carriers; exact
owner generations; partial failure and panic; complete plan validation;
shared payloads across segment descriptors; live and dead partitioning;
segment and integration transitions; stale tickets and proofs; explicit slot
reuse; cross-VM rejection and destination reacquisition; process close; VM
teardown; generation exhaustion; and terminal epoch exhaustion.

The next integration step is not another term-layer policy type. It is the
higher-layer family boundary and root-authority work that can pair this nucleus
with real fragment storage, literal registries, process attachments, and an
irreversible Unique/Shared owner state without changing ordinary process-word
projection.
