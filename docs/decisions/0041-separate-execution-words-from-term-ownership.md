# 0041: Separate execution words from term ownership

Status: Accepted (amended by ADRs 0046, 0049 and 0060; planning amended by ADR 0058)
Date: 2026-08-08

Amends: ADR 0013 (narrow `Term` representation).

Narrows: ADR 0028 (allocator pooling remains selected, while its deferral of
flat process objects no longer governs the structural-convergence program).

Relates to: ADR 0004 (canonical identity), ADR 0008 (differential testing),
ADR 0009 (feature-gated unsafe performance paths), ADR 0025 (Rust-native NIF
boundary), ADR 0029 (Rust and BEAM interop), and ADR 0040 (internal and
external identity provenance).

Design homes:

- [term and heap kernel migration](../design/term/term-heap-kernel-migration.md)
- [execution-word holder and detachment inventory](../design/term/execution-word-holder-inventory.md)
- [term RegionSet contract and layout proof](../perf/experiments/term-region-set-layout.md)
- [runtime architecture ceiling-removal plan](../plans/runtime-architecture-ceiling-removal.md)

Planning amendment: [ADR 0058](0058-deliver-interop-and-performance-together.md)
preserves inert words, explicit owners, and exact roots while reopening physical
layout and consumer sequencing. The current schemas retain one owner and exact
roots. ADR 0049 now records the sole safe physical owner and retirement of the
raw B5 control. Resource and performance acceptance remain open; historical
B5 evidence does not qualify its replacement.

## Completion-shape clarification

`TrapCompletion` has one `Resume` arm. Complete `OwnedTerm` and
`OwnedException` values remain payloads of the private standard recipes from
`resume::return_owned` and `resume::raise_owned`; they are not sibling
completion variants. This keeps every completion behind the same
`ResumeContext` terminal latch and panic-containment boundary while preserving
the direct owned-value and owned-exception installation transactions at the
destination. A second completion arm would duplicate scheduler settlement
without adding an ownership capability.

## ADR 0049 amendment

ADR 0049 supersedes ADR 0046's nonselected tournament posture and originally
selects coallocated B5 as the sole physical `RegionSetOwner` representation.
Its current amendment retires that kernel in favor of safe owned buffers and
typed cold slots without changing this holder and semantic contract. The safe
semantic and placement evidence remain decision inputs, while the rejected
source, tournament feature, candidate selector, and production-ineligible
scaffolding are deleted.

Slice 5b converts every reachable running, stopped, detached, public, literal,
metadata, and durable subsystem holder together. That cut includes spawn,
distribution, ETF, timers, scheduler I/O, ETS, persistent terms, ports,
sockets, native inboxes, resources, configuration, tracing, registries, host
replies, operands, debugger, loader, and code-server state. No generic
`OffHeapTerm`, owning-`Term` carrier, conversion authority, or holder migration
survives for C2. All runtime and public compound ingress copies into the
heap-only mailbox value; ADR 0049 removes the previously reserved dormant
`AttachedFragment` arm and attachment-specific authority from 5b. Slice 5b
qualifies every cold descriptor reference with owner generation, scope epoch,
and a distinct nonwrapping `DescriptorSlotGeneration`. That neutral slot law
does not imply `RegionAttachment`, attachment occupancy, publication guards,
or `AttachmentGeneration`. Slice 5c remains the separate possible atomic
schema and authority opening for attachment-aware tracing, typed quiescence,
receiver cleanup, retirement, reuse, current-main density, and zero-copy
attachment. It may extend the neutral descriptor-slot law only after selecting
an attachment schema. C2 optimizes Fragment policy only. Neither slice
introduces a
production representation selector.

Slice 5b also removes owning-term native authority and keeps generated
execution disabled. Every generated route selects the interpreter until C3
has completed the resident cutover, production `RunLease` is sole execution
authority, and ADR 0050's minimum C5 execution-word-safe local-region product
and statepoint contract pass. Its first native call consumes that lease.

## ADR 0046 amendment

ADR 0046 classified eventual RegionSet physical backing as a canonical
foundation representation separate from the tagged word and authorized the
smallest reversible evidence step needed to choose it. That evidence-only
packet had no facade forwarding, production constructor, runtime consumer, or
public SDK promise. It did not authorize production holder conversion,
attachment, retirement, reuse, or a default flip.

ADR 0049 subsequently selected B5 and deleted the evidence-only raw module,
feature, and tournament surface. Its current safe-owner amendment retires the
selected raw kernel as well, preserving the completed holder and semantic
contract. The original `unsafe-arena` and legacy owning ABI remain retired.

## Context

The current `dreamvm_term::Term` has the desired eight-byte outer size, but it
is an owner rather than an execution word. Its manual `Clone` and `Drop`
implementations retain, copy, or release payloads according to the tagged
family. `ProcessHeap`, interpreter registers, roots, messages, continuations,
and detached owners all store that owning value.

The first migration proof retained the same law inside family-specific
`LegacyProcessTerm` and `LegacyDetachedTerm` wrappers. That was useful for
classifying every current family, but it cannot be the production bridge. A
register or heap field can contain any BEAM term. Storing an old owning value
in one execution slot while another slot stores a copyable word creates two
ownership rules inside one graph.
Movement, root rewriting, message transfer, native spills, and stopped
continuations would then depend on which family happened to occupy the slot.

The structural-convergence program instead needs one value-movement law from
its first production constructor. Storage owners may remain family-specific
during migration. Execution storage may not.

The current proof types have no production constructor, and generated native
execution already fails closed when the migration feature is selected. The
contract can therefore be corrected before runtime state depends on the
transitional owning descriptor.

## Decision

### One private execution value and explicit owners

DREAM adopts one private `ExecutionWord` for all running and stopped VM term
storage. Version 1 has these properties:

- it is exactly 64 bits with eight-byte alignment;
- it is `Copy` from its first production use and has no drop glue;
- it is private inert storage and is `Send + Sync`;
- copying or dropping it performs no retain, release, allocation, trace,
  family dispatch, or counter update;
- raw construction, raw decoding, and owner-table access remain private;
- a word alone grants neither pointer provenance nor storage lifetime; and
- it never serves as a public Rust ownership or borrowing type.

`RegionSetOwner`, process heaps, Fragments, exact literal generations, and exact
external manifests own every reachable allocation and lease. An unmigrated
family survives only inside a family-specific owner-level descriptor held by
one of those authorities. Its resident child values use `ExecutionWord` slots;
its immutable children use exact Fragment or literal ranges. A descriptor
never stores `Term`, `OffHeapTerm`, an untyped payload, or a hidden raw process
pointer. An `ExecutionWord` may refer to that descriptor through an external
owner slot. An owning value itself never occupies an X or Y register, stack
slot, root, heap field, message, scheduler bank, activation spill, exit record,
or stopped continuation.

An immutable Fragment does not store `ExecutionWord`. It stores the distinct
private `FragmentStorageWord` selected by `fragment-word-v1`. That word has no
process-direct or interpreter-control state and is safe to retain in a sealed
cross-thread backing. Reusing compatible bit patterns does not make the two
word types interchangeable.

The current owning `Term` remains a temporary implementation input until a
family migrates. It is not the selected execution-storage type. The current
`OffHeapTerm` remains a temporary detached owner until `Fragment` replaces its
boundaries. Neither bridge becomes a second permanent representation.

### Public Rust ownership remains natural

Public Rust code continues to use:

- `TermScope<'call>`, which carries one `VmTermContext`, validated
  `RegionSetOwner`, Fragment, and literal authority, and an invariant lifetime
  brand;
- `TermRef<'call>`, a copyable, non-`Send`, non-`Sync` opaque projected handle
  whose private owner-qualified locus is either one resident `ExecutionWord`
  or one immutable Fragment or literal word plus its borrowed projection
  origin;
- `BifArgs<'call>`, which may borrow the resident execution-word slice and one
  scope and produce projected handles lazily rather than materializing an
  array of wider public handles;
- structural projections whose borrows cannot outlive that handle;
- `TermBuilder<'call>` through an explicit `NativeCall<'call>` environment;
  and
- `OwnedTerm`, exactly `Inline(PortableImmediate)` or
  `FragmentRoot(SharedSealedFragment, RootId)`.

No public API exposes an `ExecutionWord`, owner slot, raw process address, or
manifest entry. The Rust layout of the private projected locus is not a public
ABI. It must retain enough owner origin that nested immutable edges resolve
through their exact Fragment segment directory or literal owner without a
global lookup. A synchronous call may freeze movement for its process while
structural borrows are live and allocate further results in a call Fragment.
Async, dirty, suspended, cross-thread, and cross-VM work converts explicitly
to owned storage before escape.

The selected lower kernel currently offers correctness-first owned binary
observations and bounded copied windows. That is an internal projection seam,
not the completed authoring contract. Before the selected SDK facade activates,
a byte-aligned leased binary must be borrowable for the lexical call scope and
an inline packed binary must use bounded call-scope fallback storage. Neither
path may expose its lease, storage descriptor, or execution word. This is the
required backing for `DecodeRef<'a>` on `&'a [u8]` and `&'a str`; copying into
an unconstrained temporary `Vec` does not satisfy that lifetime contract.

`PortableImmediate` admits only portable small-integer, atom, empty-tuple,
and nil forms and never admits the interpreter non-value. Every nonempty compound or boxed
`OwnedTerm` is Fragment-backed. Borrowing an `OwnedTerm` creates a `TermRef`
under an explicit scope. Converting a borrowed value to owned storage builds a
Fragment, and cloning an `OwnedTerm` explicitly shares its sealed immutable
Fragment. The raw and old-owner conversion seams named `from_raw`, `into_raw`,
`from_off_heap`, and `into_off_heap` are not part of the selected API. Scoped
copy, borrow, and `TermBuilder::install_owned` replace them in 5b. If 5c later
selects attachment, it may add `TermBuilder::attach_owned`. Cross-VM
construction always uses a destination factory that reclassifies identities
and reacquires leases.

The stateless native callback shape is conceptually higher ranked over the
call brand:

```text
for<'call> fn(&mut NativeCall<'call>, BifArgs<'call>)
    -> NativeOutcome<'call>
```

`NativeCall` owns the explicit `TermBuilder` and process or call-Fragment
authority. A synchronous return or exception is installed into resident or
owned storage before the brand ends. Neither `TermRef` nor `ExecutionWord` can
be retained by a future, continuation, reply cell, or public owner.

### Versioned contract set

The following internal schemas are frozen for the first production vertical.
Their Rust field layout may remain private, but every producer and consumer
must agree on the named version and semantic fields.

| Schema | Version anchor | Frozen contract |
| --- | --- | --- |
| Execution value | `execution-word-v1` | Primary tags, bit widths, canonical encodings, copy/no-drop law, and owner-scoped projection |
| Sealed Fragment value | `fragment-word-v1` | Portable immediates, Fragment-local segment and offset edges, forbidden process and control states, sealing, and immutable projection |
| Flat object storage | `object-header-v1` | Heap-control classes, object kinds, payload-word count, forwarding limit, and scanner selection |
| Process storage authority | `region-set-v1` | `ProcessHeap` ownership, fixed direct spaces, lazy paged descriptor slots, owner generation, scope epoch, neutral `DescriptorSlotGeneration`, qualified payload and reference validation, retirement, and complete-scan reuse law; Slice 5c separately owns any later attachment selection and publication authority |
| Collector join | `root-inventory-adapter-v1` | Exclusive-authority contract, lifecycle, category, exact slot counts, one mutable enumeration, zero authorities, native zero-or-dynamic state, and rewrite capability |
| Detached graph | `fragment-v1` | VM domain, owner generation, segments, roots, consuming state machine and terminals, directed edges, attachment, and exactly-once retirement |
| External lifetime | `external-manifest-v1` | Per-edge lease identity, family, exact owner generation, descriptor location, transfer, partition, and release |
| Deferred family | `owner-descriptor-v1` | Exact family, storage owner, separated resident and immutable child storage, projection/copy/scanner obligations, and deletion prerequisite |
| Persistent detached map | `persistent-map-store-v1` | Root forms, scoped semantics, exact map-key equality, routing and public hash separation, duplicate and iteration policy, atomic update, and cross-VM rebuild |

A static artifact, native entry, root adapter, Fragment, or owner ticket with
another schema version is rejected before use. Version mismatch never falls
back to interpreting raw bits as the current schema. A later version requires
an ADR that names its compatibility or coordinated replacement rule.

No production `ExecutionWord` constructor may land until these ADR and design
contracts agree. Proof-only constructors remain doc-hidden and cannot enter a
production holder.

### `execution-word-v1`

The low three bits select one class:

| Bits `[2:0]` | Class | Payload |
| --- | --- | --- |
| `000` | Direct boxed | Complete eight-aligned process address |
| `001` | Direct cons | Complete eight-aligned process address |
| `010` | Small integer | Canonical signed i60 in a 61-bit physical payload |
| `011` | Atom | Canonical 24-bit registry index, with canonical zero upper bits |
| `100` | External boxed | 28-bit one-based owner slot and 33-bit word offset |
| `101` | External cons | 28-bit one-based owner slot and 33-bit word offset |
| `110` | Special | Exact nil (payload 0), non-value (1), or empty tuple (2) |
| `111` | Heap control | Invalid as an execution value |

Small admission follows OTP's `[-2^59, 2^59-1]` range. The remaining physical
payload encodings are invalid, as specified by the canonical Small amendment
in [ADR 0013](0013-narrow-term-representation.md). The tag layout is unchanged.

The exact Special payload 2 encodes the intrinsic empty tuple as raw word 22.
It has no destination object, header, pointer, registry, or ownership edge.
All other Special payloads remain invalid. The intrinsic is BEAM Tuple0,
including equality with legacy boxed Tuple0, tuple ordering, tuple hashing,
and ordinary ETF encoding. Physical inline storage does not classify it as
an OTP immediate. Owner and domain qualification still precede root use.

The external owner field admits slots `1..=268435455`; slot zero is invalid.
The offset field admits `0..=8589934591` words. Owner generation,
scope epoch, and per-slot `DescriptorSlotGeneration` are distinct full-width
nonzero `u64` authorities outside the hot word. They never wrap. Exhaustion
terminalizes the relevant owner, scope source, or slot. This third clock
qualifies a cold descriptor payload and references to it. It is neutral with
respect to attachment occupancy and is not `AttachmentGeneration`.

A direct word contains a numeric address candidate, not dereference authority.
Projection of a holder word (register, stack slot, mailbox entry, pin, BIF
argument) validates an exact object start in a live process block and derives
the pointer from that block's provenance. Projection of a child of a qualified
object validates its range in that block, and its exact start is a debug
assertion, because heap interiors are admitted when written and validated at
every relocation ([ADR 0060](0060-slot-scoped-storage-access.md)). In Slice 5b, an external word
validates its owner generation, scope epoch, slot,
`DescriptorSlotGeneration`, qualified descriptor payload kind, segment bound,
object start, and shape before projection. Bit 48 and every other address bit
remain address payload; no bit encodes ownership.

The private non-value code may exist only at its interpreter boundary. Public
projection, mailbox publication, ETF, and Fragment construction reject it.
`ExecutionWord` and the private `ObjectStorageWord` are inert bits and remain
`Send + Sync`. Moving or copying either word grants no pointer, projection,
lifetime, process-owner, root, or mutation authority. Direct projection still
requires an exact live block and derives provenance from that block. External
projection in 5b still requires the exact cold descriptor slot, owner
generation, scope epoch, `DescriptorSlotGeneration`, qualified payload,
bounds, object start, and shape. No safe API can perform either operation from
a word alone.

### `fragment-word-v1`

`FragmentStorageWord` is a distinct private 64-bit, eight-aligned, `Copy`,
no-drop storage value. A mutable Fragment builder is not a published or shared
owner. Successful seal is the only operation that can place its words in an
immutable `Send + Sync` `SealedFragmentBacking`.

At term-bearing positions, `fragment-word-v1` reuses the canonical small
integer, atom, empty-tuple, nil, external-boxed, and external-cons bit patterns from
`execution-word-v1`. Its external field instead means a one-based 28-bit local
`SegmentId` and a 33-bit `WordOffset` within the same Fragment backing. Segment
zero is invalid. The direct-boxed and direct-cons classes are always invalid:
a Fragment can never retain a process address. The special class admits nil
and the canonical empty tuple, and rejects the interpreter non-value.

Fragment object storage reuses canonical `object-header-v1` headers. A sealed
segment rejects forwarding, uninitialized, free, reserved, and noncanonical
control words. Sealing validates every local edge against the same backing's
segment directory, bounds, exact object start, and boxed or cons shape. It also
validates roots, descriptors, and the external manifest before publication.
Nested projection carries the already validated backing and segment origin and
continues through that local directory. It does not recover an owner through a
process-global or VM-global registry.

`FragmentBackingV1` uses the full checked `SegmentId` plus `WordOffset` as its
correctness identity. Its dense directory therefore does not impose the
historical 512-segment or `2^24`-word stride on Fragment ownership, root
resolution, sharing, or retirement. The old packed coordinate remains only a
fallible view for the proof-only 5c attachment experiment. That view admits
segment indices `0..=511` and local offsets `0..=2^24 - 1`, so
`(segment_index << 24) | local_word_offset` still fits the external offset
field exactly. Failure to fit that view rejects only the historical attachment
transition, never canonical Fragment publication or shared ownership.

#### Proof-only structural seal precursor

C1 first admits a consuming structural precursor below `fragment-v1`. Its
conceptual transition is:

```text
StructuralCandidate -> StructurallySealedCandidate
StructuralCandidate -> consumed structural rejection
```

Neither result is `Building`, `SealedUnique`, or another state in the
production Fragment lifecycle. The precursor has no VM identity domain, owner
generation, external manifest, `RegionSetOwner`, transfer, attachment,
integration, or public carrier authority. It cannot mint an `OwnedTerm`, `DetachedTerm`,
`RootId`, attachment ticket, or transferable Fragment owner. Its purpose is to
prove the storage graph that those later authorities will consume.

The feature-gated C1 implementation realizes this transition with a
thread-bound `FragmentStorageSealCandidate` and an inert `Send + Sync`
`ValidatedFragmentStorageProof`. Successful seal returns that proof beside its
exact 592-byte observation report. The report remains caller-owned and is not
retained in the proof or later Fragment lifecycle. Neither value exposes
retained words, packed roots, raw coordinates, or a mutation seam.

Every successful structural candidate has at least one exported compound root.
Each root is one immutable typed `FragmentRootLocation`, an exact private
64-bit packed segment, word offset, and boxed-or-cons shape. It is metadata,
never a raw or synthetic `FragmentStorageWord`, and occupies no segment word.
Compatible internal bit allocation does not permit conversion between those
types. The root table is immutable after structural seal. Portable small
integers, atoms, empty tuples, and nil remain `Inline(PortableImmediate)` owned values and do
not create a Fragment merely to supply a root.

The union of exported roots reaches every initialized object in every segment.
Shared descendants and shared roots form valid DAGs. A self-edge, same-segment
cycle, or cross-segment cycle is malformed and fails seal. Segment allocation
capacity may exceed its published extent only as unused capacity. No object
record or initialized word extends beyond that extent, and no initialized
orphan object, interior gap, or unclaimed word remains inside it. A builder
either removes abandoned initialized storage, compacts it into the reachable
graph, or rejects before publication; the structural seal does not retain
graph garbage.

The precursor admits headerless two-word cons cells, canonical tuples, finite
IEEE-754 floats, canonical signed-magnitude bignums, VM-local
`Ref`/`Port`/`Pid` shells, and self-describing NativeRecord objects. Tuple
payloads are term-bearing fields. A float header has exactly one scanner-owned
raw payload word, preserves signed-zero bits, and rejects infinities and NaNs.
A bignum header is followed by a closed positive-or-negative sign word and one
or more little-endian `u64` limbs. It rejects an invalid sign, zero or high-zero
magnitude, and every value representable in the canonical i60 arm. Numeric and
identity payload words are never decoded as term edges. NativeRecord validates
the exact `3 + 2*N` layout, canonical module, name, and ordered field-name
atoms, and one `0` or `1` export word; only its final values are graph children.
Seal resolves every term-bearing Atom and all NativeRecord atom metadata
through the canonical registry without interning. Every other `ObjectKind`
remains rejected until its exact immutable field and descriptor layout joins
the seal contract.

Validation is safe, iterative, and bounded by `O(S + W + E + R)` for segments,
published words, local edges, and roots. Candidate segment IDs form the dense
one-based range `1..=S`; seal accepts any input order, normalizes it, and rejects
gaps or duplicates. It validates exact object coverage, root shape, every local
target, root-union reachability, and acyclicity without native recursion.
Successful seal copies and swizzles zero payload words. The packet reports exact
checked work counts, worklist peaks, and temporary bytes for the validation
lookup, color, and traversal state. Those temporary structures are discarded.

Slice 2 retains a compact O(1) exact-start and boxed-or-cons shape index in each
private `SealedFragmentSegment`. Its selected encoding uses two bits per
published word for none, boxed, cons, or reserved. After the index admits a
boxed start, the exact canonical header is the sole family discriminator. A
payload bit pattern therefore cannot manufacture a start or select a boxed
family. The 16-byte index owner requests exactly `ceil(W / 4)` bytes per
segment, and the complete sealed segment record is 56 bytes on the supported
64-bit target. `ValidatedFragmentStorageProof` is consumed into
`FragmentBackingV1` without copying or swizzling payload words. The conversion
preserves the full normalized segment directory and revalidates every root
against retained exact-start metadata before lifecycle registration.

After the VM-wide nonwrapping Fragment generation is selected, but before the
lifecycle registration becomes live, the join moves the complete nonempty root
table into one move-only `RootGroup`. An owned opaque `RootId` contains only a
weak Fragment protocol-domain stamp, that exact generation, and a checked
nonzero ordinal. Same-domain roots from another generation and equal-generation
roots from another domain fail before ordinal lookup. The weak stamp prevents
allocation-address reuse while an ID exists but retains neither the domain nor
backing. Resolution borrows the ID, validates the exact retained start and
shape, and performs no weak upgrade, allocation, lock, registry lookup, atomic
operation, or counter update. A `RootId` alone exposes no backing, coordinate,
word, or projection authority. The backing, complete group, manifest, and
registration remain one private lifecycle and retirement unit. A later
measured sparse, paged, or hybrid representation can replace the private dense
encoding without changing these laws.

Structural rejection consumes and drops candidate segment and root storage
exactly once. The precursor owns no external leases, so this cleanup is not
`Retired` and does not claim manifest release. The later `fragment-v1` join
separately proves that rejection of a real `Building` owner drains its acquired
manifest entries exactly once.

### `object-header-v1`

Flat storage words whose low tag is `111` use bits `[5:3]` as a control class:

| Bits `[5:3]` | Control | Remaining fields |
| --- | --- | --- |
| `000` | Header | Eight-bit kind in `[13:6]`, 50-bit payload-word count in `[63:14]` |
| `001` | Forwarding | Zero-based to-space word offset, limited to 50 bits |
| `010` | Uninitialized | Canonical zero payload |
| `011` | Free | Canonical zero payload |
| `100..111` | Reserved | Rejected by version 1 |

An object contains at most `2^50` words including its header. Header kind
codes are:

```text
01 tuple, 02 float, 03 big-int, 04 ref, 05 magic-ref,
06 fun, 07 port, 08 resource, 09 pid, 0a flat-map,
0b hamt-map, 0c binary, 0d bit-binary, 0e match-context,
0f native-record
```

Cons cells remain two headerless term words. Every header kind has one exact
shape scanner. Its resident instantiation identifies `ExecutionWord` fields
and external descriptors for collection; its sealed immutable instantiation
identifies `FragmentStorageWord` fields and manifest-backed descriptors for
validation. Unknown kinds, noncanonical control payloads, object overruns, and
forwarding targets outside current to-space fail closed.

The former `0x80..=0x8f` legacy header range is not part of
`object-header-v1`. Those codes identify owner-level families under
`owner-descriptor-v1`; they do not place an owning `Term` word in a process or
Fragment object.

### `owner-descriptor-v1`

Each deferred family has one typed descriptor owned by a `RegionSetOwner`,
Fragment manifest, or exact literal owner. The descriptor records:

- the exact physical family;
- the concrete owner capability and nonzero generation;
- whether its value may be projected, copied, or transferred;
- every mutable interior execution-word slot, when any exist;
- every external lease it retains; and
- the family evidence that deletes the descriptor.

There is no generic descriptor whose contents can hide another family.
Immediates have no descriptor. A descriptor cannot expose an unvalidated
pointer, and an immutable interior cannot retain a direct process address.
Resident and immutable child ownership use distinct concrete types:

```text
ResidentChildren { slots: Box<[ExecutionWord]> }
ImmutableChildren::Fragment {
    segment: SegmentId, first_word: WordOffset, len: WordCount
}
ImmutableChildren::Literal {
    generation: LiteralGeneration, segment: SegmentId,
    first_word: WordOffset, len: WordCount
}
```

`ResidentChildren` owns inert process execution words. Its storage is `Send`
but not shared mutation authority. It is mutable only through the exact
thread-bound RegionSet execution or collection scope, and its scanner yields
every slot once. `ImmutableChildren` contains no `ExecutionWord`; it is
`Send + Sync` when its exact recorded Fragment or literal capability is
`Send + Sync`. Its ranges are immutable, validated at seal or literal
publication, co-located with that owner, and never visited or rewritten during
process collection. A range cannot name storage from a different owner,
recover an owner through a global lookup, or outlive that owner.

A family may use separate resident and immutable descriptor types or a private
descriptor generic over those child-owner types. No owning enum may combine
the resident and immutable forms and thereby impose the resident auto-trait
law on immutable owners. A borrowed read-only view may unify projection. None
of these forms may contain or alias a `Term`, `OffHeapTerm`, untyped payload,
or direct process pointer.

`DeferredFunDescriptor` carries only fun metadata, typed identity and code
leases, and one resident or immutable child owner whose words are in
environment order.
`DeferredFlatMapDescriptor` carries pair count and ordering metadata, and its
children are exactly `key0, value0, key1, value1, ...`.
`DeferredNativeRecordDescriptor` carries record metadata and field names, and
its children are values in definition order. Their owner slots are the only
edges from execution storage to those descriptors.

#### `persistent-map-store-v1`

HAMT maps use a separate detached-only descriptor. `HamtDescriptor` owns
`Arc<PersistentMapStore>` and has no mutable process word slots. The store
presents an immutable HAMT interface under a `PersistentMapScope`; its node
layout, fanout, routing-hash width and seed, and allocation strategy remain
private and reversible. Each direct HAMT key and value entry contains one
closed `PersistentRoot`:

```text
Inline(PortableImmediate)
FragmentRoot { backing: Arc<SealedFragmentBacking>, root: RootId }
```

The inline arm admits only small integers, atoms, empty tuples, and nil. It
rejects the interpreter non-value and every other boxed or compound value. A key root and its
independently replaceable value root cannot share one Fragment backing. A
retained key must not keep the replaced value graph or its manifest alive.
Multi-root storage is allowed only inside one semantic lifetime unit, such as
one key graph or one value graph whose roots are retained and retired
together. Sharing across independently replaceable entries requires a later
partitioned-backing and partitioned-manifest design with independently
retireable authority. The scope binds the exact VM semantic domain and sealed
root owners; projection can return a typed failure. The store contains roots,
routing hashes, nodes, and positions, never `Term`, `OffHeapTerm`,
`ExecutionWord`, or a process borrow.

One iterative, representation-neutral semantic kernel serves current `Term`,
scoped execution projection, and `PersistentRoot`. Its named key operation is
`exact map-key equality`, matching OTP's `EQ` use in `erts_maps_get`,
`erts_maps_put`, and `erts_maps_update` in `erl_map.c`. Key identity is always
BEAM exact equality (`=:=`): integer and float forms remain distinct, positive
and negative float zero remain distinct by bits, and compound keys recurse
exactly. Nonfinite floats are invalid BEAM terms and fail store admission.
Nested maps compare and hash independently of flat-map or HAMT representation
and insertion order. Valid DAG sharing is preserved; a malformed cyclic input
is rejected rather than admitted as a key.

Observable term and map ordering never uses a root address, Fragment identity,
HAMT path, hash, or atom registry index. Atom order is lexical atom-term order.
Map comparison follows the pinned OTP `erts_cmp_compound` contract: compare
size, then the complete key sequence in exact term order, then values in that
same sequence under the requested comparison mode. A flat map's physical key
index is an implementation detail and cannot become observable ordering.

The HAMT routing hash is VM- or store-local and need not equal OTP's private
HAMT hash. Exact-equal keys must hash equally. Numeric type tags and signed-zero
bits participate, nested map hashing is representation-independent, and every
collision performs exact key comparison. Cross-VM rebuilding recomputes the
routing hash. Erlang `phash` and `phash2` remain separate public algorithms and
reuse the representation-neutral `TermSource` adapter from `erly-term-hash`;
a routing hash is never returned as either public hash.

Point lookup, membership, removal, and existing-key probing project a borrowed
scoped key directly and allocate no Fragment. Pointer or root identity may be a
fast path but never decides semantics. A put first probes by exact map-key
equality. A changed existing-key put installs the whole incoming key and value
pair. An exact same-storage value reuses the exact HAMT root and returns the
incoming pair unused. If the key is absent, key and value conversion, lease
acquisition, routing hash, and candidate path construction all complete before
publication. Compound key and value graphs receive independently retireable
Fragment backings; publication does not join their lifetimes.
`update_existing` raises the OTP `badkey` exception without publishing any
change when the key is absent. Returning a compound key or value attaches it
through the caller's `TermBuilder`.

Construction entry points make duplicate policy explicit. Bulk source
construction keeps the first strict-key position and rightmost value. Merge
retains the right-hand value; ETF decoding rejects exact duplicate keys; and
`update_existing`
requires a prior exact key. Default `keys`, `values`, `to_list`, and default
iterator order remains unspecified. The default iterator is a bounded HAMT
path cursor, not an O(n) snapshot. Ordered or custom iteration and deterministic
ETF may materialize an order at the caller, while any retained schedule or
cache stores only roots or positions. A store retains an ordered schedule only
when every key's ordering is stable for that owner lifetime; lifecycle-sensitive
identity keys evaluate current order through the scope.

Bulk pair-comparison workspace admits selected keys only and returns typed
`SemanticWorkspaceLimit` before candidate owner cloning when its known payload
would exceed 64 MiB. One selected key needs no pair workspace. For two or more,
the bound covers the maximum product of object counts at distinct selected
positions and one plus that product times the lesser maximum object arity.
Hash-table buckets and control bytes, allocator headers, and RSS remain
unavailable and excluded from that ceiling.

Same-domain movement may retain a persistent root. Cross-VM movement rebuilds
every root through the destination factory, reacquires identity and external
leases, recomputes routing hashes and observable ordering, and rejects keys
that collapse under destination exact map-key equality before publication. The
bridge may not rebuild an entire map into one new Fragment for each update,
reject nested maps, or retain a direct process pointer. Binary, resource,
magic, identity, and literal descriptors retain exact leases in their owning
manifest.

The legacy family codes remain fixed for exhaustive classification:

```text
80 cons, 81 big-int, 82 float, 83 ref, 84 magic-ref,
85 fun, 86 port, 87 resource, 88 pid, 89 tuple,
8a flat-map, 8b hamt-map, 8c binary, 8d bit-binary,
8e match-context, 8f native-record
```

V1a admits no legacy cons or tuple descriptor. The first functional vertical
migrates those families completely. Each later family removes its descriptor,
owner operations, and bridge counters in the same family migration.

### `region-set-v1`

One process-owned `RegionSetOwner` lives inside that process's `ProcessHeap`.
It is the storage authority for:

- mutable process spaces with exact base provenance, word extents, nonzero
  owner generation, and O(1) exact-start and boxed-or-cons shape validation;
- lazily allocated, paged deferred-descriptor slots;
- each occupied descriptor slot's closed qualified payload, bounds, owner kind,
  roots, and nonzero `DescriptorSlotGeneration`; and
- exact validation of every external reference against that payload and its
  three clocks before projection.

Slice 5b contains no `RegionAttachment`, attachment occupancy,
`AttachmentGeneration`, or attachment publication guard. Slice 5c may extend
the neutral descriptor-slot law to an attachment form only after selecting its
schema and closing the independent trace, quiescence, cleanup, retirement,
reuse, and density evidence.

The owner replaces the current safe young and old `Vec<Term>` fields and the
old `unsafe-arena` `HeapRegions` authority in the atomic V1a holder conversion.
It is never an additive eight-byte sidecar. It does not live in
`ProcessRareState`, a scheduler table, a PID directory, or any other lookup
structure. `ProcessHeap` keeps fixed hot authority for direct process spaces.
Descriptor pages are cold and allocated only when occupied. Any attachment
pages remain a Slice 5c decision.

The current by-value `Process` can require a lazy move-stable owner allocation.
After C3 places one process in a boxed resident, an inline owner can be
reconsidered. Lazy pre-C3 placement, post-C3 inline placement, exact owner
field sizes, page sizes, and tiny-fragment storage are private measured
variants. The 48-byte and 64-byte layout controls in the focused packet do not
freeze a Rust layout or a universal size.

The reproducible 64-bit control is exact: current default `ProcessHeap` and
`Process` are 72 and 784 bytes, while `unsafe-arena` is 80 and 792 bytes. A
lazy eight-byte owner handle plus the current 24-byte policy models a 32-byte
heap and 744-byte enclosing process in either control. Model 48-byte and
64-byte inline owners produce 72-byte and 88-byte heaps and 784-byte and
800-byte processes. These are replacement calculations, not ABI promises.

The backend-neutral storage and projection core lives in layer-4
`dreamvm-term`. In 5b it owns representation, descriptor-slot qualification,
validation, and retirement mechanics without selecting allocation,
collection, scheduler, or mailbox policy. `dreamvm-gc` embeds one owner in
`ProcessHeap`, owns generational allocation and collection policy, and
exercises exclusive mutation authority. This lets the layer-5 native borrowing
surface project a scoped value without depending upward on the collector
crate. Attachment publication remains a separate 5c extension.

The version has three separate nonzero `u64` clocks:

- `RegionOwnerGeneration` identifies one `RegionSetOwner` lifetime;
- `TermScopeEpoch` identifies one projection, collection, or publication
  scope; and
- `DescriptorSlotGeneration` belongs to one cold descriptor slot and advances
  only if that slot is reused.

No clock substitutes for another, and none wraps. Exhaustion terminalizes the
owner, refuses a new scope, or permanently retires the slot as appropriate.
The generic external-manifest proof's table epoch is not the production slot
generation and does not select this physical layout.

In 5b, exclusive owner or collection authority installs one complete
descriptor payload while its slot is unreachable, assigns or advances the
nonwrapping `DescriptorSlotGeneration`, and only then makes qualified external
references constructible. A reference carries no receipt or ownership. Its
projection revalidates the exact owner generation, scope epoch, slot
generation, payload kind, bounds, object start, and shape. Reuse first proves
that the complete 5b root and interior scan contains no live reference to the
old generation. Parallel payload, root, and manifest tables are forbidden.

`RegionAttachment`, `TermPublicationGuard`, attachment-specific ownership,
manifest and `RootGroup` publication, and attached-handle minting are Slice 4
evidence for a possible 5c design, not part of the 5b schema. Slice 5c must
remeasure current main and select its schema before extending
`DescriptorSlotGeneration` qualification to attachment occupancy. The
historical names `AttachmentGeneration` and `AttachedPublicationReceipt` do
not authorize a second 5b clock or receipt.

`RegionSetOwner` is storage authority, not VM semantic identity or execution
authority. `VmTermContext` interprets atoms and identities. A non-cloneable
exclusive execution or collection authority covers one exact process, owner
generation, scope epoch, and root scope. Direct process projection validates
range, alignment, exact object start, and boxed-or-cons shape in owner-local
O(1) work. It performs zero attachment-page or VM-domain work and no lookup,
lock, reference-count operation, allocation, atomic operation, counter update,
or VM-count-dependent branch. In 5b only an external tag enters cold
descriptor state. Production observation is off this hot path and records
focused or stopped-owner events instead. A later 5c schema may add attachment
state without changing the direct path.

The owner and its stable storage may be `Send + !Sync`, but inert movement is
not running access. `TermScope`, `TermRef`, resident builders, any publication
guard selected by 5c, exclusive execution or collection scopes, and the
production `RunLease` remain `!Send + !Sync`. A consuming
resident-quiescence transition must publish every live root and continuation,
release every such scope and lease, and remove or pin each thread-affine
attachment if 5c admits one before yielding a safe-by-type `Send` resident
core. The destination consumes that core before minting local access. No
aggregate `unsafe impl Send` substitutes for this proof.

Descriptor retirement and reuse in 5b require a major or explicit full trace
covering all typed roots, reachable process interiors, descriptor children,
and native statepoints. A stale owner generation, scope epoch, or
`DescriptorSlotGeneration` fails before slot access. Attachment retirement and
reuse remain closed until 5c additionally proves attached handles, manifests,
typed quiescence, receiver cleanup, and density before mailbox integration.

#### C1 RegionSet convergence slices

The RegionSet work crosses review boundaries in this exact order:

1. `Contracts and layout proof` freezes the semantic and arithmetic packet
   without a production constructor or `AttachedUnique` mint.
2. `Fragment backing and root identity` introduces
   `FragmentBackingV1`, `SealedFragmentSegment` with its retained
   exact-start and shape index, and opaque `RootId` values owned by one
   move-only `RootGroup`. It still cannot mint `AttachedUnique`.
3. `VM domain and publication ownership` adds `TermDomainState` to
   `Environment` and scheduler term leases. Its proof-only
   `TermPublicationGuard` is historical 5c candidate evidence and is not part
   of the 5b descriptor schema. It still cannot mint `AttachedUnique`.
4. `Term-only owner core, append-only attach, projection, and read scan`
   contains a private move-only owner with fixed prototype process spaces and
   lazy paged cold slots. Its guarded `UniqueAttachmentCandidate` transaction,
   receipt, and `AttachedUnique` mint are proof-only historical inputs to a
   future 5c selection. The allocation-free immediate tuple-and-cons scan
   follows local references through the same backing. The packet has no
   process-heap embedding, mailbox or public constructor, typed full scan,
   retirement, reuse, or sharing policy, and selects no 5b attachment state.
   Atomic `ProcessHeap` replacement stays in 5b.
5. `Production scan and reuse convergence` has three separately reviewed
   joins. Slice 5a first installs the representation-neutral category seal,
   then binds it to owner-qualified `ExecutionWord` slots. Both packets are
   complete. Slice 5b atomically
   converts every reachable holder and interior and replaces
   `LegacyRootsetAdapter`, safe young and old vectors, `HeapRegions`, parallel
   manifest storage, and the heap-only resident mailbox value. Runtime and
   public installation use heap copy throughout 5b and cannot mint or use
   `AttachedFragment`. Slice 5b includes the complete major or explicit full
   trace needed for descriptor retirement and reuse. If 5c selects attachment,
   it extends that trace with typed quiescence, receiver-exit cleanup,
   attachment retirement and reuse, and density evidence before opening public
   and inbox zero-copy attachment. Holder correctness is already complete in
   5b.

Slices 1 through 4 and both Slice 5a proof packets are implemented under
`term-heap-kernel-migration`. Primary
assembly consumes the VM runtime-owner group's one-shot term-domain claim,
moves the unique owner into shared `Environment`, and retains the atomically
returned first scheduler lease. Every successfully constructed sibling
acquires one fresh non-cloneable lease. The environment-backed VM-wide
shutdown authority seals new admission before global halt, terminal run-loop
results, host shutdown, and CLI signal or forced-stop exits. The Slice 4 owner
joins the publication marker, two stable boxed direct-space prototypes, and a
lazy cold directory as one `Send + !Sync` lifetime. Page geometry and
exact-start index layout remain private prototype choices. It privately
publishes one boxed Fragment payload and returns only a move-only nonowning
capability with owner-borrowed projection. It adds no process storage,
production publication target, public carrier, mailbox path, retirement,
reuse, or sharing authority.

No slice claims an authority assigned to a later slice. In particular, the
atomic V1a holder replacement occurs in 5b rather than appearing as another
heap owner beside legacy storage.

#### VM term-domain lifetime

The VM identity runtime-owner group claims one term domain exactly once. One
shared `Environment` owns that `TermDomainState`: its open, closing, and
terminal state, nonwrapping owner and scope generation coordination, and
terminal-state coordination. Proof-only publication-guard accounting remains
inactive historical evidence unless 5c selects that mechanism. Every scheduler
in that VM holds one
non-cloneable term-domain lease. `TermDomainState` never owns,
discovers, or projects a process `RegionSetOwner`; process storage remains in
the scheduler-owned resident and its `ProcessHeap`.

Only a lease from that exact domain can mint private owner and scope authority.
The marker owns its exact weak domain identity, nonwrapping owner generation,
and current scope epoch. Only exclusive mutable marker access can advance the
checked scope epoch. Candidate metadata cannot bind an arbitrary generation or
epoch to a target. A 5c publication guard, if selected, must derive its witness
from this same authority.

Teardown nonblockingly seals new lease, owner, scope, and descriptor-slot
admission first. Each scheduler drops its `ProcessHeap` values, their
`RegionSetOwner` values, and its other local term stores before releasing the
lease. If 5c selects a publication guard, it borrows the same scheduler lease
and must drain before release. Releasing the final lease closes and
terminalizes `TermDomainState` exactly once. Only after the term domain is
terminal may the runtime identity owner terminalize the VM identity domain.
Retained identity projections may continue to read that final snapshot, but
neither identity nor term publication can reopen.

### `root-inventory-adapter-v1`

The scheduler's typed `RootInventory` remains the sole classification of
process term holders. Its version 1 execution-word adapter:

- consumes a `RootScope` together with the non-cloneable exclusive
  execution/collection authority for that exact process and heap epoch;
- records one lifecycle (`Running`, `Hibernate0`, `Hibernate3`, or
  `Taskless`);
- enumerates segments in `RootCategory` order with exact declared counts;
- yields mutable `ExecutionWord` slots exactly once to the collector;
- retains owner-minted zero authorities for impossible, detached, attached,
  and opaque classes;
- represents `RootCategory::NativeStatepoint` as the closed version 1 choice
  `Zero(NativeStatepointRootAuthority)` or
  `Dynamic(ExecutionWord slots)`, with exact counts and one mutable
  enumeration for the dynamic arm; and
- rejects a count mismatch, stale owner, or unclassified holder before
  movement.

Minor, major, full, hibernate, poison, and later native-statepoint collection
consume this same adapter. A collector cannot accept an independently
assembled `Vec<&mut Term>` or a mixture of owning and non-owning root slots.

C1/V1a mints the abstract authority only from the current scheduler's already
exclusive mutable task/process collection boundary. That compatibility mint
cannot escape, cross a thread, or coexist with another mutator. C3 replaces it
with the production `RunLease`, which becomes the sole mint without changing
`root-inventory-adapter-v1`. V1a can construct only the native `Zero` arm and
rejects `Dynamic`; the post-term native vertical opens `Dynamic` under the same
adapter and production `RunLease`. The version 1 root contract therefore does
not silently change when generated execution is later admitted.

The first Slice 5a packet implements the representation-neutral category seal
without claiming the final adapter authority. `RootCategorySeal<Word>` reserves
one exact flat allocation, receives one mutable provider enumeration, and
places each slot into a verified category-major range. Dictionary key and value
pairs are separated into their category ranges. The inbox retains one aggregate
O(1) declaration: messages fill its range from the front, sequence labels fill
from the back, and the label subrange is reversed once to preserve provider
order. Every category has exactly one mutable-slot or typed-zero disposition.
The typed zero bundle, including temporal native-owner absence, remains alive
through collection. A failed count, missing zero proof, extra slot, or reserved
hole rejects the seal before movement.

Production holders remain `Term`. `LegacyRootsetAdapter` is still the
`Term`-specific production consumer of a verified seal, and `Rootset` reuses
the seal's allocation without copying its slot list. The second Slice 5a
packet now binds the same seal to a fresh invariant
`CompatibilityRootScanGrant<'scan>` and owner-qualified `ExecutionWord` slots.
Only the scheduler's existing exclusive process, task, and heap split can mint
the grant inside an HRTB callback. A paired
`RegionRootAdmission<'owner, 'scan>` exclusively borrows the exact owner and
shallow-validates domain, owner generation, unchanged lexical scope epoch,
word class, and exact direct or external starting locus. The one-shot verified
view cannot escape, cross a thread, trace interiors, or establish collection
completion or quiescence.

Version 1 now names `ActiveStatepoint`, `SuspendedActivation`, and
`ParkedParentContinuation` as explicit native-statepoint subkinds. The current
active and suspended authority and a separate owner-minted parked-parent
authority prove all three zero-root. Production cannot construct `Dynamic`,
and verification rejects it explicitly. A future parked parent may publish
only an exact compact process-owned execution-word spill, never a Rust stack,
future, TLS, raw native frame, or opaque scanner. This packet does not add
dynamic native roots, graph tracing, quiescence, retirement, reuse,
`RegionSetOwner` placement, or holder conversion; those remain with their named
later slices.

### `fragment-v1`

A Fragment owns:

- its exact VM identity domain and nonzero owner generation;
- one or more flat word segments using `fragment-word-v1` and
  `object-header-v1`;
- at least one exported root through one move-only `RootGroup` of opaque
  `RootId` values, each resolving to an exact segment, word-offset, and
  boxed-or-cons location in the same backing;
- one `external-manifest-v1`; and
- one state in the consuming lifecycle below.

| Owning state | Successful consuming successor | Consuming terminal |
| --- | --- | --- |
| `Building` | `SealedUnique` | `Retired` on abort, panic, allocation failure, or seal rejection |
| `SealedUnique` | `InTransit` or `SharedImmutable` | `Retired` when the unique owner is cancelled or dropped |
| `InTransit` | `AttachedUnique` | `Retired` on rejected transfer, receiver exit, stale destination, or cancellation |
| `SharedImmutable` | `AttachedShared` | `Retired` when the final shared owner is released |
| `AttachedUnique` | `Integrated` | `Retired` when retained attachment ownership ends |
| `Integrated` | None | `Retired` after its consuming partition is installed |
| `AttachedShared` | None | `Retired` when the final attachment and shared owner are released |

`Retired` is terminal and cannot be reused or retired twice. A failure consumes
the state that encountered it; it does not roll back to an earlier owner whose
manifest could then be released again.

The unique states name the whole owner. After sharing, `SharedImmutable` and
`AttachedShared` name individual capabilities over one immutable backing; a
capability may be consumed while other shared capabilities remain. Only the
final capability retires the backing and its manifest.

`Building` is private, mutable, and unpublished. Sealing validates every
header, local segment-and-offset edge, root, manifest entry, and canonical
word before publication. It rejects every process-direct, interpreter
non-value, forwarding, uninitialized, free, reserved, foreign-segment, and
wrong-shape value. Fragment edges target the same backing through its local
segment directory or payloads retained by its manifest. They never target a
sender heap, receiver heap, unrelated Fragment, or unpinned literal
generation. A sealed shared backing is immutable and `Send + Sync`; the sealed
carrier set must satisfy the same transfer law. Every
`SealedFragmentSegment` retains the compact exact-start and shape index used by
projection. The index is compact metadata, not the historical packed 5c view
or a Fragment size bound. A root group cannot cross backing identity or split
its retirement unit.

The production seal consumes the structural precursor's nonempty typed-root,
complete root-union reachability, cycle-rejection, exact object coverage, and
zero-copy laws. It then joins VM identity, owner generation, descriptors, and
the exact external manifest before minting `SealedUnique`. Passing the
structural precursor alone never skips or substitutes for that authority join.

Sharing is explicit and irreversible for that owner. A shared Fragment is
immutable and cannot integrate. Slice 5b copies it into heap storage and uses
no attachment authority. If 5c selects zero-copy attachment after fresh
current-main evidence, it must atomically install one exact closed occupancy
with owner kind, bounds, backing, manifest, and complete `RootGroup`, then
extend the neutral `DescriptorSlotGeneration` qualification before minting an
attached handle. A selected cold publication guard would span destination
admission and that atomic publication. The same backing could then attach in
different slots in different processes. Initial projection would validate the
qualified occupancy and produce the private owner-qualified projected locus.
Nested edges would continue through the backing's local segment directory and
retained exact-start index, not through a global registry or process slot
identifiers embedded in the backing. Integration, adoption, chunk sizing,
tiny backing, and placement thresholds remain later measurable policy, not a
selected 5c schema or bound.

Every owning state carries the one manifest lineage. Retiring `Building`
drains exactly the leases acquired before failure. Retiring `SealedUnique` or
`InTransit` releases every lease not already transferred. A non-final shared
drop changes only shared-owner authority; the final `SharedImmutable` or
`AttachedShared` owner releases the manifest exactly once. These terminals
preserve the manifest conservation law below on success, failure, and final
owner drop.

`OwnedTerm` is exactly a portable immediate or a root in one shared sealed
Fragment backing. An external resource reachable from the value is retained
by that Fragment's manifest. `OwnedTerm` never wraps an execution word without
its owner and never exposes a raw owner conversion.

### `external-manifest-v1`

Each manifest entry corresponds to one descriptor edge, not merely one unique
payload allocation. It records:

- a nonzero entry identity;
- one kind: binary, resource, magic payload, exact literal generation,
  identity or external-node lease, or typed deferred-family lease;
- the exact concrete owner generation;
- the descriptor's segment and word offset; and
- one typed lease carrier whose destructor cannot unwind.

The production carrier is the closed concrete `ExternalLease` enum with
binary, resource, magic payload, exact literal-generation, identity or
external-node, and typed deferred-family variants. The production manifest is
`ExternalManifest<ExternalLease>`. Release is ordinary enum-field `Drop`; the
manifest has no release trait object, vtable, callback, or type-erased release
operation. A concrete carrier may encapsulate an already established typed
resource handle, but the manifest boundary remains closed and statically
dispatched.

A builder acquires a lease before publishing the descriptor that names it.
Construction failure releases every acquired lease. Seal proves a one-to-one
mapping between descriptor edges and entries. Sharing retains the manifest as
part of the immutable owner; it does not infer leases from copied words.

Transfer, segment adoption, and integration are consuming partitions. Every
path, including panic, allocation failure, rejected send, selective-receive
escape, receiver exit, stale owner, and VM teardown, satisfies this law per
kind and generation:

```text
acquired leases = transferred leases + released leases
```

The execution word never performs lease accounting. Cross-VM use requires an
explicit destination factory that reclassifies identities and reacquires every
destination lease. A VM-local ticket cannot be reinterpreted under another
`VmTermContext` or `RegionSetOwner`.

### Detached signals and resident mailbox values

V1a replaces procedural signal detachment with one exhaustive typed carrier.
`DetachedTerm` is internal, move-only, and exactly:

```text
Inline(PortableImmediate)
UniqueFragmentRoot(SealedUniqueFragment, RootId)
```

The inline restrictions match `OwnedTerm`. Compound and boxed values always
use the unique Fragment arm. Explicitly consuming a `DetachedTerm` may produce
a `SharedFragmentRoot`; implicit cloning or graph-shaped fallback is not
allowed.

The change is atomic across every term-bearing field in `Signal`,
`StagedSignal`, `StagedEntry`, `StagedToken`, `CrossSchedSignal`, and their
reply-cell types. It includes messages, exit, port-exit, and monitor-down
reasons, system-task identifiers, alias messages, sequential-trace labels,
introspection results, dictionary keys and values, request values, and every
field currently represented by `OffHeapTerm` in cross-scheduler transport.
Pid, port, reference, and atom fields that are identity-only stay typed as
identity values.

The process-owned fiber completion holders are part of the same V1a closure,
not C2 durable-subsystem work. `FiberPark::MultiCall` owns each accumulated
reply and server-down reason as a move-only `DetachedTerm` while the gather is
parked. Re-parking moves the complete state without cloning a carrier. Normal
completion consumes every carrier through the process resume builder; timeout,
interruption, cancellation, process exit, replacement, or drop retires every
unconsumed carrier exactly once. `FiberDeliver::EvalReturn` owns an `OwnedTerm`;
`FiberDeliver::EvalRaised` owns its reason and stacktrace as `OwnedTerm` values
beside the typed exception class. The next fiber poll consumes that completion.
Cancellation, process exit, replacement, failed resume installation, or drop
releases its owned roots exactly once. None of these fields may remain an
`OffHeapTerm` or carry a resident word or borrow.

One stable `InboxProducer` ordered queue remains the publication path. A
queued record owns its `DetachedTerm` until the receiver drains or retires it.
Drain installs through the receiver's `TermBuilder`; it never publishes a
sender execution word. Slice 5b copies into the exact heap-only resident value:

```text
Heap(ExecutionWord)
```

That value is a `RootInventory` slot. There is no parallel Fragment queue,
ownership Boolean, attached arm, tag, constructor, branch, or size cost in 5b.
Slice 5c may select and open a heap-or-attached schema only after complete
tracing, typed quiescence, receiver-exit cleanup, retirement, reuse,
current-main layout, and density proof. Sharing, integration, adoption,
chunking, and placement remain C2 policy.

Slice 5b applies the same canonical Fragment or exact named-owner law to every
durable subsystem, including spawn, timers, distribution, ETF, scheduler I/O,
ETS, persistent terms, ports, sockets, native inboxes, resource-retained
state, configuration, tracing, registries, public and host replies, operands,
literals, metadata, debugger, loader, and code-server values. C2 converts no
remaining owner.

### Suspension and completion ownership

An opaque future may not retain an execution word or return a resident term.
The selected `TrapFuture` is a `Send` future whose output is
`TrapCompletion`:

```text
TrapCompletion::Resume(Box<dyn ResumeRecipe + Send>)
```

`OwnedException` stores every term field as `OwnedTerm`. An owned return or
exception travels inside the one consuming recipe rather than in a second
completion arm. A `ResumeRecipe` owns typed `Send + 'static` plain data and may
own `OwnedTerm`, `OwnedException`, or exact detached resources, including
Fragment-backed values and external leases. It consumes itself under a
`ResumeContext<'_>`. That context supplies the exact process, a `TermBuilder`,
and the destination installer. The recipe returns only a `Returned` or
`Raised` disposition after installing its result; it cannot return or retain
an `ExecutionWord` or `TermRef`. A detached resource remains visible in the
recipe's ownership accounting until it is transferred to the builder or
released.

Generic producer adapters require captures and builders to satisfy their exact
`Send + 'static` owned contract. `TermScope`, `TermRef`, `BifArgs`, resident
builders, and running mutation authorities are not `Send`, so usable process
access fails at the type boundary. An `ExecutionWord` is transferable only as
inert private bits: no producer or completion contract accepts it, and it
cannot be projected without the missing thread-bound authority. Producers
choose either a complete `OwnedTerm` or typed data and detached resources plus
a resume recipe. Plain I/O results do not need an intermediate BEAM graph off
scheduler merely to satisfy this rule.

The process's `MailboxAwait` state owns one move-only
`MailboxResumeRecipe` while parked, beside its reference identities, deadline,
cleanup authority, and scan state. The recipe contains no raw `ExecutionWord`
or `TermRef`, but may own typed `Send + 'static` plain data and exact detached
resources. `Zero(OpaqueMailboxAwait)` means zero mutable process-word roots; it
does not mean the state is scalar-only or owns nothing.

Resolution first takes the complete await state so a wake cannot consume the
recipe twice. On a match, timeout, or interruption, the recipe consumes itself
with exactly one of `Message(TermRef<'_>)`, `TimedOut`, or `Interrupted` under
`ResumeContext<'_>`. Successful destination installation commits all builder
transfers. Construction failure, panic containment, or install failure rolls
back every unpublished builder allocation and releases every acquired or
untransferred detached lease exactly once. Cancellation and process exit take
and drop the recipe without invoking it. Failure to install the await state
consumes and retires the candidate recipe exactly once, returns a typed failure
without the recipe, and leaves no parked owner. Timer and monitor cleanup
follows the same
terminal; no path may both invoke and drop the recipe as an unconsumed owner.
Raw and state-returning built-ins use this builder and installer rather than a
raw-term shortcut.

`YieldingBifContinuation` and `DeferredMessageBuilder` are deliberately
different. A selected yielding continuation retains only scalar or host-owned
state and opaque `YieldingRootId` values. The interpreter-owned generational
slab stores its execution words, and only occupied slab slots enter the
complete `RootInventory`; the continuation has no selected word visitor.
Selected deferred message builders remain process-owned, non-`Send` state with
exact `ExecutionWord` fields, a declared count, and one complete mutable scan.
Neither protocol is fragmented or rejected. The migration build removes the
old trap and mailbox constructors in the same series, converts the central
native-trap and generated dirty paths first, then converts manual producers.
It does not blanket-disable traps or mailbox awaits.

### Fail-closed build combinations

The first production vertical is interpreter-only. Selecting it rejects:

- the current `unsafe-arena` process-heap authority;
- the legacy owning native-term ABI;
- dynamic JIT execution; and
- retained AOT execution.

Safe lowering, object generation, and artifact inspection may remain
available when they cannot execute or materialize an owning term. Generated
execution resumes only after its statepoint, literal, helper, exception,
return, spill, and side-exit paths consume the same versioned word, roots,
manifest, and code-binding authorities.

The replacement arena and compacting collector remain an ADR 0009
feature-gated algorithm over the identical word and owner contract. They need
fresh evidence. Evidence for the current cons arena, bit-48 ownership flag,
stable-box ledger, or ambient thread-local allocator does not transfer.

### Atomic interpreter-only V1a boundary

The atomic holder and heap-only mailbox conversion is Slice 5b of the C1
RegionSet sequence, after contracts, compact backing, VM publication
authority, focused internal append-only attachment, and the typed full-scan
adapter exist. The first functional holder migration commit is one atomic
interpreter-only slice. Runtime and public installation copy into
`Heap(ExecutionWord)` in 5b; they cannot mint or use `AttachedFragment`. It
changes every arbitrary-term execution and durable holder together:

- `ProcessHeap` storage and the collector's root slot type;
- interpreter X and Y banks, Y frames, and unwind storage;
- process dictionary, exception, stacktrace, pending apply, yielding BIF,
  deferred builder, pending dictionary write, I/O option, and resident inbox
  roots;
- the `RootInventory` adapter for running, hibernating, and taskless scopes;
- complete list and tuple construction, projection, comparison, hashing,
  formatting, matching, ETF, copying, and relocation;
- the complete `fragment-v1` build, seal, unique and explicit shared
  ownership, transfer, heap-copy installation, cancellation, exactly-once
  manifest release, retirement, and pre-publication terminal conservation;
- exact literal, public `OwnedTerm`, public-call, process-message,
  cross-scheduler, cross-thread, cross-VM, spawn, distribution, ETF, timer,
  scheduler-I/O, ETS, persistent-term, port, socket, native-inbox, resource,
  configuration, tracing, registry, host-reply, operand, metadata, debugger,
  loader, and code-server conversion for every valid graph;
- family-specific deferred descriptors using the separated resident and
  immutable child-owner forms, including the detached-only
  `PersistentMapStore` HAMT bridge;
- the exhaustive `DetachedTerm` conversion of signals, staging records,
  cross-scheduler records, reply cells, and parked fiber multi-call replies and
  down reasons, plus owned fiber eval completion and the heap-only resident
  mailbox value with no `AttachedFragment` arm; and
- the one consuming resume-recipe protocol for trap futures, including owned
  payloads, and mailbox await resume, while yielding and deferred-builder
  process state remains exact resident roots.

Every other family enters through an owner-level descriptor and exact scanner;
missing coverage blocks the cut rather than rejecting a valid graph. The HAMT
bridge remains detached-only and stores only persistent roots. C2 owns only
Fragment policy. All native execution remains disabled. A smaller production
change, such as one register, one root category, one signal arm, or one
suspension constructor, is not accepted because it introduces a second
value-movement law inside an arbitrary BEAM graph.

Attached publication, retirement, and slot reuse are not part of the runtime or
public 5b path. If Slice 5c selects attachment, it first extends the complete
major or explicit full trace with typed quiescence, receiver-exit cleanup, and
density evidence, then opens public and inbox zero-copy attachment together
with attachment retirement and reuse.

The Slice 5b holder cut is complete only when every applicable 5b row below
holds. A separately selected 5c opening additionally requires the rows
explicitly marked 5c; no 5c row defers holder correctness:

- layout, canonical encoding, malformed-word, stale-owner, generation,
  maximum-offset, and cross-VM property tests for both process and Fragment
  schemas, including rejection of every process-direct and transient-control
  Fragment state;
- compile proofs for `Copy`, no drop glue, private raw construction,
  inert `Send + Sync` `ExecutionWord` and `ObjectStorageWord`, movable
  `ResidentChildren`, thread-bound projection and mutation authorities,
  transferable sealed Fragment and `ImmutableChildren`, and the rejected
  feature matrix;
- exhaustive family admission and scanner tests, including exact binary,
  resource, magic, identity, literal, and legacy lease conservation;
- descriptor-shape tests proving exact resident slot enumeration, immutable
  Fragment and literal range validation and exact owner co-location, fun
  environment order, flat-map pair order, native-record field order, and the
  absence of `Term`, `OffHeapTerm`, untyped payload, or process-pointer storage
  in descriptors or their manifest lease carriers;
- persistent-store tests covering exact map-key identity, mixed numeric types,
  signed zero, lexical atom order, nonfinite rejection, nested maps, DAG
  sharing, cycle rejection, routing collisions, representation-neutral public
  hash and map order, every explicit duplicate policy, bounded cursor
  iteration, immutable path sharing, existing-key root retention, same-domain
  retention, independent key and value backing retirement across repeated
  replacement, cross-VM rebuilding, and destination exact-key collapse
  rejection without whole-map Fragment rebuilding;
- root-inventory count and poison tests for running, `hibernate/0`,
  `hibernate/3`, and taskless collection;
- forced minor, major, and full collection through every migrated holder;
- real pinned-OTP `.beam` list and tuple differentials for behavior and ETF;
- same-scheduler, cross-scheduler, cross-thread, cancellation, sender
  observation, and cross-VM transfer tests;
- 5b build, seal, unique and explicit shared ownership, transfer, heap-copy
  installation, cancellation, exactly-once manifest release, retirement,
  rejected-transfer, full-holder, literal, and public owned-term tests for the
  complete Fragment path, including proof that no resident
  `AttachedFragment` arm exists;
- if selected, 5c zero-copy attachment under different process slots,
  local-directory nested projection, atomic qualified occupancy publication
  under `DescriptorSlotGeneration`, complete major or explicit full trace and
  typed quiescence, receiver-exit cleanup, density, attached retirement, and
  slot-reuse tests;
- proof-only structural-seal tests covering nonempty packed typed roots,
  root-union reachability, initialized-orphan rejection, same-segment and
  cross-segment cycle rejection, shared DAG admission, tuple and cons scanner
  exclusivity, deep iterative traversal, temporary-memory accounting, and zero
  payload copies or swizzles without claiming production Fragment authority;
- exhaustive signal-carrier tests for every term-bearing arm, FIFO and priority
  ordering, receiver exit, cancellation, 5b heap-copy installation, and, if
  selected, 5c attachment retention and resident attached-Fragment
  classification;
- fiber completion tests covering multi-call reply and server-down accumulation,
  re-parking, timeout, interruption, cancellation, process exit, eval return,
  eval raise, failed resume installation, and exactly-once detached or owned
  retirement;
- compile-fail and runtime tests proving that trap futures cannot capture or
  return `ExecutionWord` or `TermRef`, owned recipe payloads and resume recipes
  retire exactly once, mailbox await has zero process-word roots while retaining
  its exact recipe ownership, every match, timeout, interruption, cancellation,
  exit, and install-failure terminal conserves recipe and builder resources, and
  occupied yielding slab roots and deferred builder roots are counted and
  scanned exactly;
- one real pinned-OTP `.beam` fixture that constructs a map above the flat-map
  limit with nested list and tuple keys and values, captures it in a fun,
  crosses a signal and cross-scheduler boundary, forces collection and yield,
  suspends and exercises cancellation, performs an ETF round trip, and checks
  the exact result, with a native-record companion fixture when required; and
- counters proving zero clone, drop, retain, release, owner lookup, and family
  dispatch from ordinary execution-word movement.

The Slice 5b series does not claim completion while any of these superseded seams
remain reachable in the migration build:

- owning `Term` in an execution holder, descriptor child, root adapter,
  resident mailbox value, yielding continuation, or deferred builder;
- `LegacyProcessTerm`, `LegacyDetachedTerm`, `Term`, `OffHeapTerm`, `Any`, or a
  raw process pointer as an `owner-descriptor-v1` payload;
- shared HAMT keys, values, routing state, or ordered materializations that
  store `Term` rather than `PersistentRoot` handles or positions, or a default
  iterator that retains an O(n) snapshot;
- a persistent key and independently replaceable value sharing one Fragment
  backing or manifest-retirement unit without a selected partition authority;
- public or native-boundary `from_raw`, `into_raw`, `from_off_heap`, or
  `into_off_heap` conversion, ambient construction authority, or an argument
  slice of owning terms;
- `Signal::detach_payloads`, an `OffHeapTerm` field in any signal, staging,
  cross-scheduler, token, or reply-cell record, a second signal Fragment queue,
  or the resident mailbox `off_heap` Boolean;
- an `OffHeapTerm` in `FiberPark::MultiCall::{replies, server_down}` or
  `FiberDeliver::{EvalReturn, EvalRaised}`, or a fiber terminal that can clone,
  leak, or retire one of those owners twice;
- a trap future returning `Result<Term, Exception>`, a raw-term trap or mailbox
  constructor, an `OwnedException` containing resident terms, or a recipe that
  can return or retain an execution word, a mailbox await without one exact
  recipe owner, or a recipe terminal without builder rollback and lease
  conservation; or
- an uncounted term-bearing field in `YieldingBifContinuation` or
  `DeferredMessageBuilder`, or any attempt to make those process-owned states
  opaque, detached, or `Send`.

No reachable runtime `OffHeapTerm`, generic conversion, or owning-`Term`
carrier survives Slice 5b. Public boundary ownership uses `OwnedTerm`; every VM
holder uses `ExecutionWord`, canonical Fragment, or an exact named owner. C2
cannot recreate the generic representation.

Process-density, allocation, live and retained bytes, simultaneous-space peak,
pause, and safe-versus-arena evidence still gate the later default flip. That
ledger includes descriptor registries and child storage; HAMT nodes, root
handles, Fragment backings, routing state, caches, bounded cursors,
caller-owned ordered materializations, and `Arc` operations; queued
`DetachedTerm` and attachment-table retention; resume-recipe state; large and
nested HAMTs; and deep signal and mailbox backlogs. HAMT accounting never
labels an O(n) default-iteration snapshot as required storage. Slice 5b uses
only `Heap(ExecutionWord)`. The historical two-arm mailbox packet is evidence
for 5c, which must remeasure current main and accept an explicit size,
indirection, lifecycle, and density bound before selecting a schema. These
gates do not permit an owning execution slot during Slice 5b.

## ADR 0013 amendment

ADR 0013 remains the record that selected an eight-byte tagged representation,
immediate small integers and atoms, private pointer projection, canonical BEAM
semantics, and audited provenance handling. ADR 0040 remains authoritative for
pid, port, reference, and VM-identity provenance.

This ADR supersedes ADR 0013's assumption that the tagged `Term` owner is the
final execution value. It also supersedes any transitional rule that permits
an owning `Term` inside execution storage until the last family migrates. The
new private `ExecutionWord` reuses compatible tag choices but separates value
movement from storage ownership immediately.

### ADR 0028 narrowing

ADR 0028's CLI allocator selection remains in force: jemalloc is the default,
mimalloc remains an opt-in choice, and embedding applications retain allocator
control. Its decision to defer flat process objects behind the old allocation
revisit triggers no longer governs this program.

The trigger is now structural: owning register words, stable-box ledgers,
graph-shaped detachment, generated-code projection, public roots, and fixed
cons slabs share one ownership ceiling. The replacement arena still needs
fresh allocator, density, and pause evidence under ADR 0009 before becoming
the default.

## Consequences

- Runtime value movement has one law before any family constructor migrates.
- Transferable immutable graphs use a separate sealed word and local owner
  directory. Moving inert process words never transfers their projection or
  lifetime authority.
- Deferred families can move independently without entering hot execution
  storage as owners.
- Resident and immutable descriptor owners retain their natural auto traits,
  and external release remains a closed statically dispatched operation.
- Public Rust retains ordinary ownership and borrowing instead of exposing VM
  representation details.
- The first functional commit is wider than one term family implementation
  because every arbitrary-term holder must change together.
- Slice 5b includes the complete Fragment and boundary correctness conversion
  for every valid family and durable owner, including typed signal and
  cross-scheduler carriers, process messages, fiber reply and eval completion,
  trap and mailbox suspension, spawn, distribution, ETF, timers, scheduler
  I/O, ETS, persistent terms, ports, sockets, native inboxes, resources,
  configuration, tracing, registries, public and host replies, operands,
  literals, metadata, debugger, loader, and code-server state. C2 selects
  sharing, integration, adoption, chunking, and placement policy only. Native
  statepoint and code-lifetime integration remain later verticals with named
  deletion prerequisites but no old term owner.
- Current proof bridges that contain an owning `Term` remain useful inventory
  and classification evidence, but must be replaced before production use.
- This decision changes maintainer architecture only. No current public or
  BEAM-observable behavior changes until a functional migration lands with its
  required documentation and differential evidence.
