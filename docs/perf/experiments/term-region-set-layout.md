# Term RegionSet contract and layout proof

Status: selected C1 contract and layout evidence, compact backing and root
identity implemented, no process storage change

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

The contract packet itself changed no constructor, heap, collector, Fragment
lifecycle, or mailbox path. The ordered slice 2 implementation now consumes a
structural proof into compact Fragment backing and private root identity. It
still changes no process storage or mailbox path and does not mint
`AttachedUnique`.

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

The values do not select a physical owner. Before mailbox integration, the
implementation packet must measure empty, one-root, and tiny tuple or cons
backings, attachment-page occupancy, descriptor-page occupancy, and the size
and maximum indirection of both resident mailbox arms. A lazy owner may be the
right pre-C3 representation because the current process record moves by value.
An inline owner remains a post-C3 candidate once a boxed resident makes its
address stable.

Reproduce the assertions with:

```console
cargo run -q -p dreamvm-process \
  --example term_region_set_layout_packet --no-default-features
cargo run -q -p dreamvm-process \
  --example term_region_set_layout_packet --no-default-features \
  --features unsafe-arena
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
and atomic publication. It owns rollback for an unpublished candidate and
selects or advances the nonzero attachment generation before atomically
publishing one closed slot containing that generation, its owner kind and
bounds, one backing, one manifest, and one move-only `RootGroup`. Only after
the complete slot is visible may it mint an attached handle. Direct process
projection acquires no guard and does zero attachment-page, domain, lock,
reference-count, allocation, atomic, or observation work.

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
backings or split retirement. The append-only focused internal attachment slice
is the first slice allowed to consume a `UniqueAttachmentCandidate` and mint an
internal `AttachedUnique`; earlier slices cannot.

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
4. `ProcessHeap-owned append-only attach, projection, and read scan` installs
   fixed process spaces and lazy paged cold slots in one process-owned
   `RegionSetOwner`. The focused internal path may first consume a candidate,
   publish the closed slot, and mint `AttachedUnique`. It adds no public
   constructor, inbox integration, retirement, or reuse.
5. `Production scan and reuse convergence` is split into three reviewable
   joins:
   1. 5a adds the typed full-scan adapter.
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
