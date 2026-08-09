# Term RegionSet contract and layout proof

Status: selected C1 contract and private Slice 4 proof implemented, compact
storage tournament narrowed to B4 and B5 without production selection, no
process storage change

## Outcome

C1 places one process-owned `RegionSetOwner` inside `ProcessHeap`. It replaces
the current young and old snapshot vectors and the feature-gated
`HeapRegions` authority in the atomic V1a conversion. It is never an additive
eight-byte sidecar, a field in `ProcessRareState`, or state recovered through a
scheduler or PID-indexed table.

The semantic layout has fixed hot process-space authority and lazily allocated,
paged cold attachment and descriptor slots. Whether the owner itself is a lazy
move-stable allocation before C3 or an inline field after the resident becomes
boxed is a private measured choice. The 48-byte and 64-byte inline candidates
below are arithmetic controls, not frozen Rust layouts or universal size
limits.

The contract packet itself changed no constructor, heap, collector, or mailbox
path. The ordered Slice 2 implementation consumes a structural proof into
compact Fragment backing and private root identity. Slice 4 adds a private
term-only owner core, transactional append-only attachment, borrowed
projection, and immediate tuple-and-cons scan without embedding the owner in
`ProcessHeap`. It is the first slice that can mint an internal
`AttachedUnique`, but that capability remains nonowning, thread-bound, and
unavailable to production consumers.

## Reproducible current and candidate layout

The example asserts these exact current 64-bit layouts and replacement
arithmetic:

| Build | Current `ProcessHeap` | Current `Process` | Lazy replacement heap/process | Inline 48-byte owner heap/process | Inline 64-byte owner heap/process |
| --- | ---: | ---: | ---: | ---: | ---: |
| default | 72 | 784 | 32 / 744 | 72 / 784 | 88 / 800 |
| `unsafe-arena` | 80 | 792 | 32 / 744 | 72 / 784 | 88 / 800 |

The replacement heap models retain the current 24 bytes of collection policy.
The lazy candidate adds one eight-byte move-stable owner handle. The inline
candidates model 48-byte and 64-byte owners. Each process result is computed as
`current Process - current ProcessHeap + replacement ProcessHeap`, so none is
an additive sidecar estimate.

The values do not select a physical owner. The concrete
[owner-placement candidates](term-region-set-placement-candidates.md) test the
current semantic components against the pre-C3 bounds and reject both measured
arrangements. Before mailbox integration, the implementation packet must also
measure empty, one-root, and tiny tuple or cons backings, attachment-page
occupancy, descriptor-page occupancy, and the size and maximum indirection of
both resident mailbox arms. An inline owner remains a post-C3 candidate once a
boxed resident makes its address stable.

Reproduce the assertions with:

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
the replacement `ProcessHeap` at 32 bytes and its inline process model at 744
bytes, but makes the empty requested process total 872 bytes. A concrete lazy
split requests only 32 empty placement bytes and totals 776 bytes per process,
but adds one structural allocation and one direct and cold dereference when
inhabited. A 40-byte compact core with three fixed backing handles passes the
numeric placement limits and totals 784 requested bytes per empty process. It
is still rejected because a fixed backing cannot hold arbitrary BEAM objects,
while adding safe boxed chunks loses bounded depth and constant-time owner
lookup. The linked placement packet records the exact layouts, depths,
allocation counts, first-use amplification, and 10,000 and 100,000 process
totals.

The 32-byte `ProcessHeap` and 744-byte inline process target therefore still
requires one thin eight-byte handle whose placement requests at most 40 empty
bytes. The follow-on
[compact storage-kernel tournament](term-region-set-storage-kernel.md) retains
the current full exact-domain marker through its higher-ranked owner callback.
It narrows backing to B4, a 32-byte core plus separate unified backing control,
and B5, a 32-byte header coallocated with all sections as the leading
hypothesis. Both request 40 empty bytes including the handle, but both require
a custom audited allocation kernel. ADR 0046 authorizes only a default-off,
production-unreachable B4 and B5 evidence tournament in one audited module. It
does not select B5, create a production owner, or authorize Slice 5b. Slice 4
proves semantics and accounting; the safe tournament proves checked layouts
and a failure-conserving relocation oracle, but neither selects owner placement,
direct-index encoding, page geometry, or a production constructor.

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

The expanded placement tournament rejects every safe composition, including a
fixed-backing shape that passes the numeric envelope. The joined tournament
retains B4 and B5 but writes no unsafe code. Physical selection remains stopped
until one scalable candidate proves all of these:

- zero empty direct and cold backing allocations;
- at most one owner-placement allocation;
- direct indirection depth at most two and cold indirection depth at most three;
- zero direct-path `Arc` operations;
- exact owner-bound VM and term-domain qualification with full-width clocks;
- fallible growth, stable direct addresses, and constant-time exact-start
  validation without a fixed capacity or unbounded chain;
- measured descriptor and resident-mailbox sizes; and
- acceptable linear requested-byte evidence at process density.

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

## Frozen authority and publication contract

Three nonzero, nonwrapping clocks have different jobs:

| Clock | Scope | Exhaustion result |
| --- | --- | --- |
| Owner generation | One `RegionSetOwner` lifetime | Terminalize that owner rather than reuse its identity |
| Scope epoch | One projection, collection, or publication scope | Refuse a new scope rather than revive an old authority |
| Attachment generation | One attachment slot, advanced only on reuse | Retire the slot rather than wrap into an old handle |

No clock substitutes for another. A `TermPublicationGuard` is acquired only
while the VM term domain is open and while the exact destination owner
generation and scope epoch are live. The cold guard spans candidate admission
and publication. All fallible preparation precedes publication. The
transaction selects a nonzero attachment generation on a copied clock, builds
one closed Fragment payload, installs one complete occupied slot, and only
then commits its slot cursor and mints `AttachedUnique`. Rejection retires the
candidate once and commits no clock. The guard remains live through
linearization. Its release path cannot unwind after publication: normal state
keeps exact conservation, while impossible underflow, overflow, corrupt
telemetry, or control-lock poison makes guard accounting sticky inconclusive.
Inconclusive telemetry cannot narrow publication authority and cannot support
an exact accounting claim. Direct process projection acquires no guard and
does zero attachment-page, domain, lock, reference-count, allocation, atomic,
or observation work.

`TermDomainState` coordinates generations, publication-guard accounting, and
terminal state, but never owns, discovers, or projects process RegionSets. VM
teardown nonblockingly seals new publication admission first. Every guard
borrows its scheduler lease, so each scheduler drops its guards,
scheduler-owned `ProcessHeap` values, their `RegionSetOwner` values, and other
local term stores before releasing that lease. The final lease terminalizes
the term domain exactly once. Only afterward may the runtime identity owner
terminalize identity state.

`RootId` is meaningful only within its owning move-only `RootGroup`. Every root
in a group shares one backing slot and one retirement unit. A group cannot span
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

Retirement and slot reuse remain closed until a major or explicit full trace
proves all root categories, reachable process interiors, descriptor children,
attached handles, manifests, and native statepoints complete, followed by typed
quiescence. This packet supplies no such proof.

## Ordered C1 slices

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
3. `VM domain and publication ownership` adds the shared term-domain state,
   scheduler term leases, and `TermPublicationGuard`. It still does not
   implement or mint `AttachedUnique`.
4. `Term-only owner core, append-only attach, projection, and read scan` is
   complete. One move-only owner contains two fixed prototype process spaces,
   a publication marker, and lazy paged cold slots. Its private guarded path
   consumes a candidate, publishes one boxed sole-owner Fragment payload, and
   only then mints a move-only nonowning `AttachedUnique`. Borrowed projection
   and immediate tuple-and-cons scan preserve local graph order and sharing.
   The slice adds no process-heap embedding, public constructor, mailbox
   integration, retirement, reuse, or sharing policy.
5. `Production scan and reuse convergence` is split into three reviewable
   joins:
   1. Both 5a packets are complete. The representation-neutral category seal
      and counter evidence are described in
      [term-root-category-seal.md](term-root-category-seal.md). Its completed
      owner-bound `ExecutionWord` adapter adds weak scan identity, shallow
      exact-owner admission, and a non-escaping higher-ranked scan authority.
   2. 5b atomically replaces `LegacyRootsetAdapter`, the young and old vectors,
      `HeapRegions`, and any parallel manifest table for every V1a holder and
      interior, including the closed resident-mailbox schema. Runtime and
      public installation use heap copy throughout 5b. They cannot mint or use
      `AttachedFragment`.
   3. 5c adds the complete major or explicit full trace, typed quiescence,
      receiver-exit cleanup, retirement and reuse, and density evidence. Only
      after those proofs pass does it open public and inbox zero-copy
      attachment. V1a completes only at the end of 5c.

This order deliberately separates proof of the backing, VM publication
authority, focused attachment, production holder conversion, and eventual
reuse. Passing one slice never implies the authority of a later slice.
