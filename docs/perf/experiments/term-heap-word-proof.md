# Term heap word representation proof

Status: authoritative feature-gated private C1 prerequisite, no production
path change

ADR 0049 amends the production clock interpretation of this V0 proof. The
surrogate table generation and global replacement epoch below remain
historical proof inputs only. Production 5b uses distinct nonwrapping owner
generation, scope epoch, and `DescriptorSlotGeneration`. It installs one
complete qualified cold descriptor payload while unreachable before permitting
a reference, and it has no attachment occupancy, receipt, publication guard,
or `AttachmentGeneration`.

## Outcome

The selected hybrid address contract fits in one exact 64-bit word without an
address ownership flag or exposed-provenance reconstruction. The migration
feature now has one central private `ExecutionWord`, distinct
`FragmentStorageWord`, checked storage coordinates, and `object-header-v1`
implementation in `dreamvm-term`, not a second representation tournament or
an integration-test-local candidate.

The packet fixes:

- every primary execution tag;
- the external owner-slot and word-offset partition;
- the Fragment-local segment, offset, count, and range law;
- portable Fragment immediates, local references, and canonical headers;
- rejection of every process-direct and mutable-heap Fragment state;
- flat header, forwarding, and allocator-control fields;
- one closed owner-descriptor metadata code for every current owning family,
  outside execution and object storage;
- canonical malformed and reserved rejection; and
- the 64-bit target boundary.

The exact words are `Copy + Send + Sync`, have no drop glue, and occupy and
align to eight bytes. They are inert bits: moving or sharing a word grants no
owner, provenance, lifetime, projection, root, or mutation authority. Their
raw constructors and decoders are private. A doc-hidden explicit proof facade
is the only mint and raw-classification seam, remains `!Send + !Sync`, and no
production holder accepts any word type.

A test-only `dreamvm-gc` safe backend stores those identical object words in
stable `Box<[ObjectStorageWord]>` owners. It mints fresh branded process
scopes, recovers direct pointers only from an owning allocation's provenance,
models the reuse algorithm under caller-supplied complete root and manifest
scan premises, validates the surrogate external table generation and global
replacement epoch, and records exact structural-work counters.
`SafeExecutionHeap` and `SafeExternalTable` prove
`Send + !Sync`; they may move as exclusive storage owners but cannot authorize
shared access. Process and external access tickets, projected words,
projection scopes, live and completed scans, and quiescence capabilities all
prove `!Send + !Sync`. The feature-gated `MigrationHeapAuthority` retains the
same thread-bound mutation law. These traits are derived from safe fields and
compile assertions, not an `unsafe` auto-trait implementation.

No current `Term` constructor, `Clone`, `Drop`, projection, collector, mailbox,
interpreter, or native path uses this encoding yet. Default features and
default target support are unchanged.

## One central execution table

Every execution word is eight bytes and eight-aligned. Its low three bits name
one class.

| Bits `[2:0]` | Class | Payload |
| --- | --- | --- |
| `000` | Direct process boxed object | Complete eight-aligned address |
| `001` | Direct process cons | Complete eight-aligned address |
| `010` | Small integer | Signed i61 in bits `[63:3]` |
| `011` | Atom | Canonical 24-bit registry index; upper payload zero |
| `100` | External boxed object | 28-bit owner slot and 33-bit word offset |
| `101` | External cons | 28-bit owner slot and 33-bit word offset |
| `110` | Special | Exact nil or interpreter-private non-value code |
| `111` | Heap control | Never an execution value |

Compile-time assertions pin the boxed, cons, small, atom, special, mask, i61,
and external-slot constants against the current `Term` and external-manifest
authorities. Unit tests encode current small integers, atoms, nil, and
non-value through both implementations and require identical raw words.

The selected design document carries exact versioned contract anchors. The
term tests include that document and fail if the anchors disappear. The enum
tables, encoders, decoders, and tests all consume the same central source
constants.

## Direct address provenance

A direct word is an address candidate, not a pointer capability. The proof
facade's direct mint reads the numeric address with `ptr.addr()`. It does not
expose allocation provenance. Structural decoding returns only the address and
boxed-or-cons class.

The safe proof backend owns a stable boxed word slice and its exact object-start
map. Its higher-ranked callback creates a fresh invariant process-scope brand.
Projection performs this sequence:

1. validate the owner identity and full nonzero `u64` heap generation;
2. check the candidate against the allocation's complete byte extent;
3. require an exact recorded object start and matching boxed-or-cons class;
4. derive a raw pointer from the live allocation base with `with_addr`; and
5. return the corresponding safely indexed word reference.

The test requires the derived pointer to equal the address of that exact slice
element. There is no integer-to-pointer cast, exposed-address recovery,
arbitrary-range provenance discovery, dereference before validation, or global
object table. All address bits are payload, including bit 48 and every higher
bit. Synthetic high-address words decode structurally but cannot project
unless an owner actually contains that object start.

The process scope itself cannot escape its callback or cross a thread. A raw
copyable word can move because it is inert storage and roots and object fields
must hold words across execution. The word cannot validate or project its own
address. Reusing that address therefore requires a complete stopped root and
mutable-interior scan. The proof API names that premise directly:

```text
begin_root_and_interior_scan
  -> record every live direct word
  -> complete_root_and_interior_scan
  -> prove_quiescent
  -> replace_quiescent
```

A scan containing one edge cannot mint quiescence. A successful replacement
increments the nonzero `u64` process generation, and an old ticket fails before
the block is probed. Generation `u64::MAX` permanently disables replacement
without changing the block.

Calling `complete_root_and_interior_scan` is the proof harness's explicit
assertion that its input was complete. The test backend does not yet obtain
that fact from the runtime `RootInventory`. It proves that the reuse algorithm
is sound under the supplied premise, not that production root discovery
already supplies the premise or that this backend is production authority.

The future root inventory must make scan completeness real. If an unreported
word can survive address reuse, this direct design is not sound and production
integration stops. The proof does not pretend the current handwritten root
lists already discharge that premise.

## External owner field

The external payload uses all 61 available bits:

| Field | Bits | Exact range |
| --- | --- | --- |
| Primary class | `[2:0]` | Boxed `100` or cons `101` |
| Owner slot | `[30:3]` | `1..=268435455` |
| Word offset | `[63:31]` | `0..=8589934591` |

One owner segment can contain `2^33` words, or 64 GiB. That exceeds the
big-endian `u32` IFF chunk ceiling and OTP's `(1 << 24) - 1` tuple-arity
ceiling. At the slot maximum, even the existing 16-byte attachment metadata
would consume almost 4 GiB before vector or allocator overhead. Segment-based
fragment construction allows a larger graph to use several owners.

The word deliberately carries no generation. This proof backend uses a table
generation and global replacement epoch to exercise stale-ticket rejection.
Those test clocks are not the production RegionSet layout. `region-set-v1`
instead keeps distinct full-width, nonzero, nonwrapping owner generation, scope
epoch, and per-slot `DescriptorSlotGeneration` outside the hot word.
Production resolution validates those exact authorities and the complete
qualified payload before the slot, then checks offset plus object length with
checked arithmetic. The separate anchors are:

```text
execution-word-external-proof-v0: owner-slot=28,word-offset=33,table-generation=u64,global-replacement-epoch=u64
region-set-v1: owner-generation=u64,scope-epoch=u64,descriptor-slot-generation=u64
```

Slot replacement follows the analogous explicit proof path:

```text
begin_root_manifest_and_interior_scan
  -> record every live external word
  -> complete_root_manifest_and_interior_scan
  -> prove_quiescent(slot)
  -> replace_quiescent
```

One reported edge prevents replacement. Replacement increments the global
epoch, making an earlier ticket stale before any slot probe. Epoch `u64::MAX`
terminalizes reuse without releasing or changing the old owner. An old word
paired with a new ticket would name the new occupant, so complete quiescence is
load-bearing. As on the direct side, the completion call is a caller-supplied
test premise rather than a mechanical `RootInventory` and manifest traversal.
If the production authorities cannot prove that no old word survives, V0 must
reopen the partition for an in-word generation instead of weakening stale-word
rejection.

## Object storage and owner-descriptor metadata

Primary tag `111` is heap-private. Bits `[5:3]` select one class.

| Bits `[5:3]` | Class | Canonical payload |
| --- | --- | --- |
| `000` | Flat object header | Eight-bit kind and 50-bit payload-word count |
| `001` | Forwarding | At most a 50-bit to-space word offset |
| `010` | Uninitialized | Zero |
| `011` | Free | Zero |
| `100..111` | Reserved | Always rejected |

A header stores its kind in bits `[13:6]` and payload length in bits
`[63:14]`. The maximum payload is `(1 << 50) - 1` words. Including the header,
the maximum object is `1 << 50` words or `1 << 53` bytes, matching the current
64-bit process-heap ceiling. Checked object-end arithmetic rejects an object
that would exceed its owner. Forwarding uses bits `[63:6]`, but canonical
decoding rejects any value above the same 50-bit ceiling and then checks the
actual to-space length.

Future flat object kinds occupy `0x01..=0x0f`: tuple, float, bignum, reference,
magic-reference shell, fun, port, resource shell, pid, flat map, HAMT
descriptor, binary shell, bit-binary shell, match context, and native record.
The kind decoder exhaustively tests all 256 byte values. Zero and every unused
code are malformed.

`object-header-v1` rejects every `0x80..=0x8f` code. Those codes remain only as
the closed `OwnerDescriptorFamilyCode` metadata table in the legacy-family
bridge, in the exact current family order: cons, bignum, float, reference,
magic reference, fun, port, resource, pid, tuple, flat map, HAMT, binary, bit
binary, match context, and native record. They never enter process or Fragment
word storage and never prefix an opaque owning `Term` payload.

Immediate values have no owner-descriptor code. Every non-immediate family has
exactly one code, but that metadata carries no raw-word constructor, storage
layout, owner capability, or projection operation. The exact family code keeps
deletion monotonic: each migrated family removes one compatibility arm without
leaving a legacy object kind in the word schema.

## Fragment-local storage and coordinates

`FragmentStorageWord` is a distinct eight-byte type, not a process execution
word. It reuses the canonical i61, atom, nil, external-boxed, external-cons,
and `object-header-v1` bit patterns. The external fields instead mean one
local segment and word offset in the same eventual backing. Structural
classification grants no backing, directory, object-start, shape, seal,
projection, or lifetime authority.

The coordinate bounds are exact:

| Coordinate | Exact range | Meaning |
| --- | ---: | --- |
| `SegmentId` | `1..=268435455` | One-based 28-bit local segment identity |
| `WordOffset` | `0..=8589934591` | Stored word in a segment |
| `WordCount` | `0..=8589934592` | Empty through one complete 64 GiB segment |

Zero `WordCount` is an empty range. `2^33` words represents a complete segment
from offset zero even though the final stored-word offset is `2^33 - 1`.
Range validation performs checked addition and requires
`first + len <= segment_words <= 2^33`.

Fragment classification rejects both process-direct tags, including the zero
address pattern, and rejects the interpreter non-value. It admits canonical
headers but rejects forwarding, uninitialized, free, reserved, dirty control,
unknown header, and other noncanonical states. There is no conversion between
`ExecutionWord` and `FragmentStorageWord`. This packet deliberately adds no
builder, backing, directory, seal, manifest, RegionSet, projection, or GC
consumer.

## Counter evidence

The safe proof backend uses a local checked observer. It adds no global atomics
and is absent outside feature tests. Every increment uses `checked_add`; an
overflow returns a typed backend error before further work, so a saturated
packet can never be interpreted as evidence. The representative successful
paths record:

| Operation | Structural decode | Direct block probe | Direct projection | External ticket check | External slot probe | External projection |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Direct boxed projection | 1 | 1 | 1 | 0 | 0 | 0 |
| External boxed projection | 1 | 0 | 0 | 1 | 1 | 1 |

The direct row mechanically pins the hot-path requirement: it performs no
external ticket check, slot probe, attachment lookup, or owner-generation
operation. These counters belong to the proof backend; production observation
stays off ordinary direct projection and records focused or stopped-owner
events instead. Structural, header, and forwarding decode counters each count
one attempt, whether it succeeds or rejects. A decode failure adds exactly one
malformed rejection. A structurally valid word rejected for class, owner,
range, object start, or bounds adds exactly one authority rejection instead. A
stale safe process-block generation, surrogate table generation, or surrogate
global replacement epoch adds exactly one stale rejection before any owner
probe. Focused tests pin each denominator, including the overflow error.

## Malformed and stale rejection

The tests cover:

- null direct words, foreign blocks, interior addresses, and kind mismatch;
- every primary tag and every object-kind byte;
- canonical i61, atom, special, header, forwarding, uninitialized, and free
  upper fields;
- checked Fragment segment, offset, count, empty-range, full-segment, and
  range-end boundaries;
- Fragment-local boxed and cons references plus every forbidden process and
  mutable-heap state;
- slot zero, missing slots, offset and object-end bounds, and overflow;
- heap-control escape to execution and non-value escape to a public value;
- stale process generation, table generation, table identity, and global
  replacement epoch;
- live-edge refusal before direct-address or external-slot reuse;
- direct process-generation and global replacement-epoch exhaustion without
  wrap or mutation; and
- total classification or rejection for arbitrary `u64` input.

Property tests round-trip every generated i61, atom index, external slot and
offset, Fragment segment and offset, selected object kind, and header size.
They classify or reject every generated arbitrary raw word under both storage
schemas. The encoding implementation contains no unsafe block.

This V0 evidence does not prove independent production clocks. Future
`region-set-v1` evidence must reject stale owner generation, stale scope epoch,
and stale `DescriptorSlotGeneration` independently before slot access. It must
also exercise each clock's nonwrapping exhaustion terminal without mutating or
reviving the relevant owner, scope source, or slot.

## Supported targets

This migration encoding is an explicit 64-bit pointer contract. Compile-time
assertions require `u64`, `usize`, pointers, `ExecutionWord`,
`FragmentStorageWord`, and `ObjectStorageWord` to be eight bytes, with word
alignment of eight. Unit and integration tests also pin `Copy + Send + Sync`,
no drop glue, private raw operations, checked coordinate construction, and the
absence of an `ExecutionWord` conversion. The privacy matrix compile-fails
direct raw construction, raw decoding, object-storage construction, unchecked
Fragment coordinates, and cross-word conversion. GC compile assertions pin the
safe owners as `Send + !Sync` and the mint, projection, access, scan,
quiescence, and migration-mutation authorities as `!Send + !Sync`. The bits
are not a serialized format, so host endianness does not affect
classification.

Selecting `term-heap-kernel-migration` on a non-64-bit pointer target produces
one feature-scoped compile diagnostic. The default build does not select the
feature and does not change its current target set. DREAM will not maintain a
second execution-word encoding for narrower targets without a new product and
design decision.

## Mechanical evidence

Run the encoding and safe-backend packets with:

```console
cargo test -p dreamvm-term --features term-heap-kernel-migration \
  --lib execution_word
cargo test -p dreamvm-term --features term-heap-kernel-migration \
  --test execution_word_ui
cargo test -p dreamvm-gc --features term-heap-kernel-migration \
  --lib execution_word_proof
cargo clippy -p dreamvm-term -p dreamvm-gc --all-targets \
  --features term-heap-kernel-migration -- -D warnings
just term-heap-kernel-matrix
```

The first production constructor remains blocked on a real `RegionSet`, exact
owner descriptors, concrete manifest and storage adapters, the complete
production root adapter, and a real `ProcessHeap` safe owner backend. Exact
per-family payload and trace-slot layouts also remain family migration work.
Those are authority and integration prerequisites, not open questions in the
64-bit bit allocation.
