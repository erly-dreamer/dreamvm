# Term RegionSet contract and layout proof

Status: selected C1 contract and production ProcessHeap ownership implemented;
B5 selected by ADR 0049 with admitted-universe stopped collection

ADR 0049 now selects coallocated B5 as the sole production RegionSet. This
packet retains the historical safe semantic and placement evidence. Its process
rows describe the measured experiment, not the current production layout. Its
nonselection and later-ADR claims no longer govern production. The audited
foundation schema and density proofs enforce the selected physical gate.
Production 5b uses owner generation, scope epoch, and neutral nonwrapping
`DescriptorSlotGeneration`. Every attachment clock, receipt, guard, and
`RegionAttachment` layout below is historical 5c candidate evidence only.

## Outcome

C1 places one process-owned `RegionSetOwner` inside `ProcessHeap`. It replaces
the current young and old snapshot vectors and the feature-gated
`HeapRegions` authority in the atomic V1a conversion. It is never an additive
eight-byte sidecar, a field in `ProcessRareState`, or state recovered through a
scheduler or PID-indexed table.

The production semantic layout has fixed hot process-space authority and
lazily allocated, paged cold descriptor slots. Attachment slots remain a 5c
candidate. Whether the owner itself is a lazy
move-stable allocation before C3 or an inline field after the resident becomes
boxed is a private measured choice. The 48-byte and 64-byte inline candidates
below are arithmetic controls, not frozen Rust layouts or universal size
limits.

The contract packet itself changed no constructor, heap, collector, or mailbox
path. The ordered Slice 2 implementation consumes a structural proof into
compact Fragment backing and private root identity. Slice 4 adds a private
term-only owner core and historical transactional append-only attachment
candidate, borrowed projection, and immediate tuple-and-cons scan without
embedding the owner in `ProcessHeap`. Its internal `AttachedUnique`, receipt,
and guard are unavailable to production consumers and select no 5b or 5c
schema.

## Historical current and candidate layout

The retired experiment driver asserted these 64-bit layouts and replacement
arithmetic. Its source remains available in source history:

| Build | Current `ProcessHeap` | Current `Process` | Lazy replacement heap/process | Inline 48-byte owner heap/process | Inline 64-byte owner heap/process |
| --- | ---: | ---: | ---: | ---: | ---: |
| default | 112 | 800 | 72 / 760 | 112 / 800 | 128 / 816 |
| `unsafe-arena` | 120 | 808 | 72 / 760 | 112 / 800 | 128 / 816 |

The replacement heap models retain the current 64 bytes of collection policy,
including all five binary virtual-heap words. The lazy candidate adds one
eight-byte move-stable owner handle. The inline candidates model 48-byte and
64-byte owners. Each process result is computed as
`current Process - current ProcessHeap + replacement ProcessHeap`, so none is
an additive sidecar estimate. The selected ProcessHeap implements the five
binary-vheap laws through one private whole-policy value.

The values do not select a physical owner. The concrete
[owner-placement candidates](term-region-set-placement-candidates.md) test the
current semantic components against the pre-C3 bounds and reject both measured
arrangements. Before mailbox integration, the implementation packet must also
measure empty, one-root, and tiny tuple or cons backings, attachment-page
occupancy, descriptor-page occupancy, and the size and maximum indirection of
both resident mailbox arms. An inline owner remains a post-C3 candidate once a
boxed resident makes its address stable.

Historical driver commands (the example and its experiment features are
retired):

```console
cargo run -q -p dreamvm-process \
  --example term_region_set_layout_packet --no-default-features
cargo run -q -p dreamvm-process \
  --example term_region_set_layout_packet --no-default-features \
  --features unsafe-arena
```

## Slice 4 owner and attachment evidence

The current private proof owner remains 128 bytes on the pinned 64-bit
toolchain: 24 bytes for its publication marker, 32 bytes for each of two
direct-space owners, and 40 bytes for the cold directory. It is a nonselected
semantic prototype. Boxing it behind the required thin eight-byte handle keeps
the replacement `ProcessHeap` at 72 bytes and its inline process model at 760
bytes, but makes the empty requested process total 888 bytes. A concrete lazy
split requests only 32 empty placement bytes and totals 792 bytes per process,
but adds one structural allocation and one direct and cold dereference when
inhabited. A 40-byte compact core with three fixed backing handles passes the
numeric placement limits and totals 800 requested bytes per empty process. It
is still rejected because a fixed backing cannot hold arbitrary BEAM objects,
while adding safe boxed chunks loses bounded depth and constant-time owner
lookup. The linked placement packet records the exact layouts, depths,
allocation counts, first-use amplification, and 10,000 and 100,000 process
totals.

The 72-byte `ProcessHeap` and 760-byte inline process target therefore requires
one thin eight-byte handle whose placement requests at most 40 empty bytes.
The follow-on storage comparison retained the full exact-domain marker through
its higher-ranked owner callback and established the 32-byte coallocated B5
header as the only organization satisfying the selected structural contract.
ADR 0049 selects B5. The rejected implementation, evidence feature, and
tournament scaffolding are deleted; repository history retains the comparison.
Slice 4 still proves semantics and accounting, while the selected private B5
module owns current layout, provenance, relocation, and lifecycle evidence.

The owner report is a structural ledger of requested live owner backing. An
empty owner reports zero direct or cold backing bytes and zero live backing
allocations. That excludes the owner value or a future placement box, the
shared term-domain allocation referenced by its marker, allocator rounding,
alignment and metadata, transient `Vec` reservations or reallocations during
construction, and RSS. The focused populated direct-space fixture owns five
object words and five dense-byte prototype index entries, so it reports 45
requested direct bytes across four live boxes and zero cold bytes. Candidate
direct validation leaves that report unchanged.

The inhabited Slice 4 layouts are exact 64-bit assertions:

| Type | Size | Alignment |
| --- | ---: | ---: |
| `RegionSetOwner` | 128 | 8 |
| `ColdAttachmentDirectory` | 40 | 8 |
| `AttachmentSlotState` | 24 | 8 |
| `VacantAttachmentSlot` | 8 | 8 |
| `OccupiedAttachmentSlot` | 24 | 8 |
| `RegionAttachment` | 8 | 8 |
| `AttachedUniquePayload` | 128 | 8 |
| `SealedFragmentBacking` | 128 | 8 |
| `AttachedPublicationReceipt` | 56 | 8 |
| `AttachedUnique` | 56 | 8 |
| `AttachedProjection` | 40 | 8 |

`RegionAttachment::Fragment` contains one box to the 128-byte payload, rather
than placing that payload in every vacant slot. The payload solely owns the
sealed backing, attached manifest, root group, and Fragment identity. The
capability contains only its nonowning target and attachment receipt. The
borrowed projection contains no owning reference to the payload or backing.

For a two-slot page and one simple one-root Fragment, the live cold ledger is:

| Component | Requested bytes | Live allocations |
| --- | ---: | ---: |
| Directory pointer backing | 16 | 1 |
| One attachment page | 48 | 1 |
| One attached payload box | 128 | 1 |
| Fragment backing | 73 | 4 |
| Total | 265 | 7 |

The directory value starts with zero capacity and therefore requests no empty
backing. The observed first `Vec` capacity is two pointers, which accounts for
the 16-byte directory row. The Fragment row contains the segment-directory
box, root-table box, one nonempty word `Vec`, and one nonempty packed-index box.
The structural Fragment authority derives those allocations from the actual
retained owners and registers both their count and requested bytes.

`FragmentLifecycleSnapshot` independently observes the same 73 bytes and four
allocations for lifecycle conservation. Those rows overlap the Fragment row
above. They may replace that row when cross-checking equality, but must never
be added to the 265-byte or seven-allocation physical total. The ledger
includes no allocator rounding, metadata, RSS estimate, or fabricated
allocation.

The occupied slot preserves the next per-slot generation after publishing the
current one. Every fallible directory, page, payload, and lifecycle preparation
happens before the slot becomes visible. Deterministic faults at each boundary
leave the slot cursor, per-slot generation, and owner marker unchanged and
retire the unpublished candidate once. The success path installs one complete
occupied state, then commits the slot cursor and mints its capability. Focused
tests also exercise page boundaries, maximum nonwrapping generation,
slot-clock exhaustion, stale scope, wrong owner generation, foreign domain,
and closing-domain rejection.

Checked density arithmetic records 1,280,000 inline prototype-owner bytes and
zero empty backing bytes for 10,000 owners. At 100,000 owners it records
12,800,000 inline bytes and zero empty backing bytes. These checked linear
totals are evidence about the present prototype, not a placement selection.

The expanded placement tournament rejected every safe composition, including
a fixed-backing shape that passed the numeric envelope. ADR 0049 subsequently
selected coallocated B5 as the sole 64-bit production representation. The
selected B5 production kernel must now prove all of these:

- zero empty direct and cold backing allocations;
- at most one owner-placement allocation;
- direct indirection depth at most two and cold indirection depth at most three;
- zero direct-path `Arc` operations;
- exact owner-bound VM and term-domain qualification with full-width clocks;
- fallible growth, stable direct addresses, and constant-time exact-start
  validation without a fixed capacity or unbounded chain;
- measured descriptor and resident-mailbox sizes; and
- acceptable linear requested-byte evidence at process density.

## Current private B5 stopped collection

The selected private B5 kernel now has one consuming stopped full-reachability
transaction for its already admitted physical universe. The existing bounded
nonrecursive trace is the only graph law: binary-vheap accounting projects its
lease totals, while collection consumes its transient exact-start and
descriptor-slot marks. No mark, bitmap, remembered-set, or policy field is
added to the owner layout.

The transaction preserves young and old section identity and their capacities,
then compacts reachable objects and descriptors in stable source order. This
proves physical reclamation and rewrite mechanics, not promotion, heap growth,
post-peak shrink, or collection cadence. Descriptor-slot generation exhaustion,
layout, and fallible reservations are checked before payload clones where the
current record permits. The candidate is fully retraced before the sole owner
swap. Rollback returns the byte-identical source owner and roots and retires
candidate clones. Commit retires unreachable Arc-backed descriptor payloads
and the replaced owner once.

Cycle, DAG, alias, island, support-only binary lease, every current admitted
family, and descriptor-generation properties cover the safe transaction. A
strict-provenance Miri case covers direct relocation, cold compaction, stale
references, rollback, and terminal retirement. This evidence does not close
fresh arbitrary-input admission: the current build path still does not prove
unrestricted graph closure. It also adds no `ProcessHeap` consumer, production
root holder, public surface, Fragment carrier, deferred family, or density
claim.

Reproduce the load-independent ownership, allocation, geometry, direct-space,
clock-exhaustion, movement, domain-isolation, and compile-fail boundaries with:

```console
cargo test -p dreamvm-term --no-default-features \
  --features term-heap-kernel-migration region_set
cargo test -p dreamvm-term --no-default-features \
  --features term-heap-kernel-migration --test region_set_ui
```

The exact current owner layout can be inspected without freezing it with:

```console
RUSTC_BOOTSTRAP=1 cargo rustc -p dreamvm-term --lib \
  --no-default-features --features term-heap-kernel-migration \
  -- -Zprint-type-sizes 2>&1 | rg 'RegionSetOwner|DirectProcessSpace|ColdAttachmentDirectory'
```

## Compact tuple and cons backing

`CompactTupleConsBackingV1` uses a private segment directory whose compact
coordinates have a `2^24`-word stride and exactly the bounded domain needed by
this packet: segment indices `0..=511` and local word offsets
`0..=2^24 - 1`. Flattening a coordinate as
`(segment_index << 24) | local_word_offset` maps adjacent segments to adjacent,
nonoverlapping intervals and therefore covers exactly `2^33` words without a
collision. The maximum packed coordinate is exactly `2^33 - 1`. It fits the
33-bit external word field exactly. On the supported 64-bit target, the full
logical envelope is 64 GiB.

The `mise.toml` toolchain pins OTP 29.0.5. Its
`erts/emulator/beam/erl_term.h` defines `MAX_ARITYVAL` as `(1 << 24) - 1` and
aliases `ERTS_MAX_TUPLE_SIZE` to it. A maximum-arity tuple plus its one header
word therefore occupies exactly one `2^24`-word stride. This proves the compact
coordinate envelope for the first tuple and cons backing. It does not impose a
universal Fragment, segment, binary, or large-object limit.

Every production `SealedFragmentSegment` retains a compact index that can
validate an exact object start and boxed-or-cons shape in O(1) work. The index
encoding stays private. The compact-backing implementation selects
a dense two-bit-per-word table for the existing tuple-and-cons structural proof
and unique lifecycle. It uses the closed states none, tuple, cons, and reserved,
and checks the state before tuple header and arity or cons extent. It requests
exactly `ceil(W / 4)` bytes per segment. At a full stride that is 4 MiB beside
128 MiB of payload, or 3.125 percent. The lifecycle now enforces the
512-segment and `2^24`-stride external directory, moves the complete nonempty
root table into a move-only `RootGroup`, and binds owned opaque `RootId` values
to the exact protocol domain and Fragment generation. It does not prove that
dense indexing is best for tiny fragments. Sparse, paged, and hybrid
replacements remain later measured choices.

## Frozen 5b qualification and historical attachment proof

Three nonzero, nonwrapping clocks have different jobs:

| Clock | Scope | Exhaustion result |
| --- | --- | --- |
| Owner generation | One `RegionSetOwner` lifetime | Terminalize that owner rather than reuse its identity |
| Scope epoch | One projection, collection, or publication scope | Refuse a new scope rather than revive an old authority |
| `DescriptorSlotGeneration` | One cold descriptor slot, advanced only on reuse | Retire the slot rather than wrap into an old reference |

No clock substitutes for another. In 5b exclusive owner or collection
authority installs one complete descriptor payload while its slot is
unreachable, assigns or advances `DescriptorSlotGeneration`, and only then
permits a qualified reference. Projection revalidates all three clocks plus
payload kind, bounds, exact object start, and shape. The reference carries no
receipt or ownership.

The `TermPublicationGuard`, attachment generation, receipt, and
`AttachedUnique` transaction measured below are historical Slice 4 evidence
for a possible 5c design. They are not production clock or publication
authority. Slice 5c must rerun current main and select its schema before it may
extend the neutral descriptor-slot law to attachment occupancy. Direct process
projection acquires no guard and does zero descriptor-page, domain, lock,
reference-count, allocation, atomic, or observation work.

`TermDomainState` coordinates owner and scope generations and terminal state,
but never owns, discovers, or projects process RegionSets. VM teardown
nonblockingly seals new owner, scope, and descriptor-slot admission first. Each
scheduler drops its `ProcessHeap` values, their `RegionSetOwner` values, and
other local term stores before releasing its lease. If 5c selects a publication
guard, it must borrow and drain under that same lease. The final lease
terminalizes the term domain exactly once. Only afterward may the runtime
identity owner terminalize identity state.

In the historical Slice 4 proof, `RootId` is meaningful only within its owning
move-only `RootGroup`. Every root in a group shares one backing slot and one
retirement unit. A group cannot span
backings or split retirement. Slice 4 is the first slice to consume a
`UniqueAttachmentCandidate` and mint an internal `AttachedUnique`. Projection
revalidates the nonowning target receipt, occupied slot, attachment generation,
Fragment identity, root, packed coordinate, exact object start, and shape
before it returns a borrowed view. Its immediate tuple-and-cons scan allocates
nothing and performs no recursion. Nested local references resolve against
that same borrowed compact backing, without RegionSet reentry or any global
lookup. A focused 10,000-deep tuple chain demonstrates iterative caller
traversal without native recursion. The scan is not the typed complete
semantic adapter assigned to 5a.

This historical packet supplies neither production 5b descriptor retirement
and reuse nor a 5c attachment proof. The selected private B5 kernel now proves
roots, admitted interiors, admitted descriptor children, and stale
`DescriptorSlotGeneration` rejection for its stopped precursor. The 5b cut
still needs every production holder, native statepoint, unrestricted fresh
admission, and authoritative policy integration. A later 5c selection
additionally needs attached handles, manifests, typed quiescence, cleanup,
retirement, and reuse.

## Historical ordered Slice 4 evidence

1. `Contracts and layout proof` freezes these laws and measurements. It does
   not implement or mint `AttachedUnique`.
2. `Compact backing and root identity` introduces
   `CompactTupleConsBackingV1`, retained exact-start metadata on
   `SealedFragmentSegment`, and `RootId` within a move-only `RootGroup`. It
   still does not implement or mint `AttachedUnique`. This slice is complete:
   structural seal normalizes dense one-based segment IDs, retains the two-bit
   O(1) start-kind index, and returns the 592-byte report outside the proof and
   lifecycle. The lifecycle moves those allocations into the bounded backing
   and complete nonempty group. A root ID uses a weak protocol-domain stamp,
   the VM-wide nonwrapping Fragment generation, and a nonzero ordinal. Private
   resolution rejects domain and generation mismatches before ordinal lookup,
   then rechecks exact start and shape without allocation, locks, registry
   lookup, atomics, counters, or a weak upgrade. A stale ID retains neither the
   domain nor backing.
3. `VM domain and publication ownership` adds the shared term-domain state and
   scheduler term leases. Its proof-only `TermPublicationGuard` is 5c candidate
   evidence. It still does not implement or mint `AttachedUnique`.
4. `Term-only owner core, append-only attach, projection, and read scan` is
   complete historical 5c candidate evidence. One move-only proof owner
   contains two fixed prototype process spaces, a publication marker, and lazy
   paged cold slots. Its private guarded transaction and `AttachedUnique` mint
   select no production clock, receipt, or occupancy. Borrowed projection and
   immediate tuple-and-cons scan preserve local graph order and sharing. The
   slice adds no process-heap embedding, public constructor, mailbox
   integration, retirement, reuse, or sharing policy.
5. `Production scan and reuse convergence` is split into three reviewable
   joins:
   1. Both 5a packets are complete. The representation-neutral category seal
      and counter evidence are described in
      [term-root-category-seal.md](term-root-category-seal.md). Its completed
      owner-bound `ExecutionWord` adapter adds weak scan identity, shallow
      exact-owner admission, and a non-escaping higher-ranked scan authority.
   2. 5b atomically replaces `LegacyRootsetAdapter`, the young and old vectors,
      `HeapRegions`, and any parallel manifest table for every reachable holder
      and interior. The resident mailbox stores only `Heap(ExecutionWord)`;
      runtime and public installation use heap copy throughout 5b, with no
      dormant attached arm. The complete major or explicit full trace closes
      descriptor retirement and reuse in the same slice.
   3. If 5c selects attachment, it extends that trace with typed quiescence,
      receiver-exit cleanup, attachment retirement and reuse, current-main
      layout, and density evidence before opening public and inbox zero-copy
      attachment. Holder correctness is already complete in 5b.

This order deliberately separates proof of the backing, VM publication
authority, focused attachment, production holder conversion, and eventual
reuse. Passing one slice never implies the authority of a later slice.
