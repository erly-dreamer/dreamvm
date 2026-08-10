# Term RegionSet owner placement candidates

Status: historical candidate evidence complete; B5 selected by ADR 0049; no
process storage change

ADR 0049 closes the selection this experiment informed. Coallocated B5 is the
sole 64-bit production representation. B4 and all candidate-selection
scaffolding are deleted before 5b; the measured candidate comparisons remain
historical evidence only. The 72-byte `ProcessHeap` and 784-byte `Process`
controls predate the binary-vheap fields. The current-main remeasurement below
records 112 and 824 bytes for the safe build. Production B5 authorization still
requires its own fresh density packet after all five binary-vheap laws land.

The attachment-oriented slot clock in this historical tournament is not the
5b contract. Production 5b uses owner generation, scope epoch, and neutral
nonwrapping `DescriptorSlotGeneration` for qualified cold descriptor payloads
and references. Attachment occupancy and receipts remain a 5c selection.

## Outcome

At the time of this tournament, no physical `RegionSetOwner` placement was
selected. ADR 0049 subsequently selects B5. The first tournament found an exact
40-byte compact-marker envelope, but no safe composition met the layout,
fallibility, address-stability, growth, and authority laws together. The
follow-on
[compact storage-kernel tournament](term-region-set-storage-kernel.md) now
closes the joined authority and backing search. It keeps the existing 24-byte
exact-domain marker and narrows backing to a 32-byte full-marker core plus one
separate unified backing as the B4 control, or a 32-byte full-marker header
coallocated with all backing sections as what was then the B5 leading
hypothesis.

Both retained organizations required a new audited allocation kernel. The
packet therefore stopped before unsafe code and production selection. It added
checked layout, exact-start, relocation-order, failure-conservation, and
benchmark observations only.

The closest numeric composition is:

```text
ProcessHeap
  Box<CompactCore>                         8 bytes

CompactCore
  owner generation + scope epoch         16 bytes
  young backing owner                     8 bytes
  old backing owner                       8 bytes
  cold backing owner                      8 bytes
                                           --------
                                           40 bytes
```

Three `Option<Box<FixedBacking>>` values demonstrate that layout using only
safe Rust. It requests one 40-byte placement allocation, no empty backing,
uses direct and cold depths of two and two, and performs no direct `Arc`
operation. It is still rejected. A fixed backing places an arbitrary
compile-time ceiling on a BEAM object. Adding boxed chunks makes the maximum
depth and owner lookup linear in the chunk count, while objects still cannot
span separately allocated chunks as one contiguous direct object.

Production authority remains unchanged. The physical compositions are private
to `term-heap-kernel-migration`; their report is read-only. No `ProcessHeap`,
process constructor, collector, mailbox, holder, `AttachedUnique` mint, or
publication path uses them.

## Selection laws

A selected pre-C3 placement must prove all of these together:

- exactly one eight-byte handle inside `ProcessHeap`;
- no more than 40 requested empty out-of-line representation bytes;
- zero requested empty direct and cold backing bytes;
- no more than one structural owner-placement allocation when empty or
  inhabited;
- direct final-backing depth no greater than two and cold-slot depth no greater
  than three;
- zero direct-path `Arc` operations;
- checked requested-byte density at 10,000 and 100,000 processes;
- separate full-width, nonzero, nonwrapping owner generation, scope epoch, and
  `DescriptorSlotGeneration` for production 5b;
- exact VM and term-domain isolation in an owner-bound scope;
- stable direct addresses between explicit stopped relocation transactions;
- constant-time exact-start and object-shape validation;
- independent young and old collection semantics with scalable growth;
- lazy cold descriptor storage and exact qualified slot reuse generations;
  Fragment attachment and manifest coownership remain a 5c candidate; and
- typed allocation failure before publication, implemented in safe Rust unless
  a fresh unsafe ruling and its evidence have landed.

Depth counts pointer dereferences from the `ProcessHeap` handle through the
final direct word backing or cold slot page. Cold payload depth includes the
payload box after the slot page. Structural placement allocations exclude a
box that directly is a word backing or slot page. They include boxes that only
hold another descriptor such as `Vec` before its separate backing.

## Measured safe compositions

The report separates numeric bounds from semantic completeness. This matters
because the fixed-backing composition passes every numeric bound but cannot
represent the complete RegionSet contract.

| Evidence | Boxed semantic | Lazy split | Compact boxed components | Compact fixed backing | Bound |
| --- | ---: | ---: | ---: | ---: | ---: |
| Inline handle bytes | 8 | 8 | 8 | 8 | 8 |
| Empty placement bytes | 128 | 32 | 40 | 40 | at most 40 |
| Empty owner bytes | 136 | 40 | 48 | 48 | at most 48 |
| Empty direct backing bytes | 0 | 0 | 0 | 0 | 0 |
| Empty cold backing bytes | 0 | 0 | 0 | 0 | 0 |
| Empty placement allocations | 1 | 1 | 1 | 1 | at most 1 |
| Inhabited placement allocations | 1 | 2 | 4 | 1 | at most 1 |
| Direct depth | 2 | 3 | 3 | 2 | at most 2 |
| Cold-slot depth | 3 | 4 | 4 | 2 | at most 3 |
| Cold-payload depth | 4 | 5 | 5 | 3 | informational |
| Direct `Arc` operations | 0 | 0 | 0 | 0 | 0 |
| Numeric bounds pass | no | no | no | yes | yes |
| Current prototype semantics retained | yes | yes | no | no | informational |
| Complete selection contract | no | no | no | no | yes |
| Selected | no | no | no | no | all laws |

The boxed semantic prototype is the current 128-byte owner behind one box. The
lazy split retains the current 24-byte marker in a 32-byte core and adds one
104-byte semantic-storage box when inhabited. The compact boxed-components
shape uses a 16-byte marker layout and three `Option<Box<Component>>` handles.
Its core fits, but a fully inhabited owner has the core plus three descriptor
boxes, and each descriptor still has its own backing.

The compact fixed-backing shape uses the same 16-byte marker layout and three
direct backing handles. Its measured direct backing holds 64 words and 64
one-byte start states in 576 bytes. Its cold backing holds 64 current 24-byte
slot states in 1,536 bytes. Those boxes are backing allocations, not placement
allocations.

## Representation bytes, backing bytes, and first use

The 40-byte core is always-live representation. Its one allocation is charged
even for an empty process. A direct block, cold page, attached payload, and
Fragment backing are inhabited backing. They must be counted, but they are not
empty placement and must not be relabeled to make a candidate pass or fail.

The rejected fixed shape exposes its first-use amplification:

| Backing use | Requested bytes | 64-byte lines | Requested amplification |
| --- | ---: | ---: | ---: |
| One direct word in 64-word backing | 576 | 9 | 72x over 8 data bytes |
| One cons in 64-word backing | 576 | 9 | 36x over 16 data bytes |
| Eight direct words | 576 | 9 | 9x over 64 data bytes |
| Full 64 direct words | 576 | 9 | 1.125x over 512 data bytes |
| One cold slot in 64-slot backing | 1,536 | 24 | 64x over one 24-byte slot |
| Eight cold slots | 1,536 | 24 | 8x over 192 slot bytes |
| Full 64 cold slots | 1,536 | 24 | 1x over 1,536 slot bytes |

The direct full-backing density is 7.11 data words per requested cache line.
The full cold density is 2.67 slots per requested cache line. These are
requested layouts on rustc 1.95.0 for `x86_64-unknown-linux-gnu`, not allocator
rounded usable size or RSS. The attached 128-byte payload and exact Fragment
backing remain separate ledger rows.

## Empty-process density

The current safe 64-bit `Process` is 824 bytes and its `ProcessHeap` is 112
bytes. Replacing that heap with the 72-byte policy-plus-handle model leaves 784
inline bytes. The 64-byte policy model includes the five binary virtual-heap
words but does not claim that the current B5 precursor implements their laws.
Adding the out-of-line placement gives these checked requested totals:

| Model | One process | 10,000 processes | 100,000 processes |
| --- | ---: | ---: | ---: |
| Current safe process | 824 | 8,240,000 | 82,400,000 |
| Boxed semantic prototype | 912 | 9,120,000 | 91,200,000 |
| Lazy-split semantic prototype | 816 | 8,160,000 | 81,600,000 |
| Either 40-byte compact core | 824 | 8,240,000 | 82,400,000 |

The compact owner alone requests 48 bytes per process, including its handle,
or 480,000 and 4,800,000 bytes at the two density checks. These arithmetic
checks do not fabricate an allocator header. A future compact backing
organization must charge its actual in-allocation owner headers and alignment
padding on every inhabited backing. It must also report allocator-observed
rounding or metadata in a separate physical-residency ledger rather than
silently treating requested bytes as the complete resident cost.

## Fresh-eyes standard-library audit

No safe standard-library rearrangement closes the remaining envelope:

| Shape | Why it is rejected |
| --- | --- |
| Compact marker plus three `Vec` values | The 16-byte marker plus three 24-byte headers requires an 88-byte core. |
| Compact marker plus three existing `SmallVec<[T; 0]>` values | Each owner is also 24 bytes on this target. It has fallible reserve, but the core is still 88 bytes and spill can relocate live direct words. |
| Compact marker plus three `Option<Box<Vec<_>>>` values | The core is 40 bytes, but descriptor boxes make four structural allocations and direct depth three. Cold slot and payload depths become four and five. |
| Compact marker plus three `Box<[_]>` values | Each slice owner is a 16-byte fat pointer, so the core is at least 64 bytes. Boxing each fat owner restores an eight-byte handle by adding the same allocation and depth failures. |
| Compact marker plus one unified `Vec` | The 40-byte core fits, but one homogeneous safe buffer cannot retain contiguous direct words, packed exact-start metadata, movable cold slots, and owned payloads together. An enum changes direct-word stride. Nested boxes add depth. Cold growth also becomes a direct relocation event and couples young, old, and cold policy. |
| One fixed box per young, old, and cold space | The numeric bounds pass, but the capacity is a toy ceiling. A chain permits more boxes, not an arbitrary contiguous object, and makes exact owner lookup and maximum depth linear. |
| Reclaim bytes elsewhere in `Process` | No current field deletion supplies a proven compensation while retaining scheduler policy and the resident contract. Compensation becomes a candidate only with an exact full-process layout and deletion packet. |

Stable Rust 1.95 also leaves `Box::try_new` behind `allocator_api`. A safe
`Vec::try_reserve` can report allocation failure, but its three-word inline
owner is the layout problem above. There is therefore no safe standard owner
that is simultaneously one word, fallible, dynamically sized, and able to
hold the required direct two-section allocation.

## Thin-container dependency audit

No third-party container is added by this packet. Source inspection considered
`thin-vec` 0.2.19 and `slimvec` 0.4.9 because both expose a safe one-word
container with a zero-allocation empty state. On this target, each inhabited
allocation begins with two `usize` fields, so its 16-byte header must be added
before element bytes and alignment padding.

Neither crate exposes `try_reserve` or fallible construction. `thin-vec` has an
explicit unimplemented `try_reserve` test block and routes allocation failure
to `handle_alloc_error`. `slimvec` documents panic on allocation failure and
uses `alloc` or `realloc` internally. Both also permit implicit in-place
reallocation, which is not a valid direct-space growth operation once an
`ExecutionWord` carries an address. Neither crate directly provides the
coallocated word array plus packed exact-start section that remains one
tournament candidate.

Using either dependency would outsource an unsafe allocation kernel without
meeting typed failure, direct relocation, or backing-shape requirements. The
candidate is rejected before dependency policy or throughput can decide it.

## Joined tournament result and next dependency

The tournament retained the full 24-byte marker through the existing
higher-ranked owner callback. A lifetime-branded RAII scope remained its
ergonomic control. Compact generation-plus-epoch markers are rejected because
they cannot durably reject a foreign term domain in safe Rust. Exact domain
identity does not come from coincident clocks or construction convention.

The tournament retained two purpose-built organizations. B4 places the full
marker and one pointer in a 32-byte boxed core, followed by a separate unified
backing allocation. B5 starts one coallocation with the same 32-byte marker and header,
then stores the descriptor and all backing sections. Both request one 32-byte
empty owner and zero empty backing. For the focused eight-young, four-old,
two-cold geometry, both request 240 out-of-line bytes. B4 uses two live
allocations and direct depth two; B5 uses one allocation and direct depth one.
Their byte equality kept B4 a real falsification control rather than an
artificially weaker shape.

The safe paired-index observation reports a fourfold byte reduction for the
two-bit index but about 2.60 times slower sequential lookup across 16,384 words
in the short development-host run. That negative result keeps dense versus
packed metadata open for representative point-projection and collection
measurements.

ADR 0046 authorized an audited raw allocation tournament that tested B4 and B5
through the same mandatory Miri, property, injected-failure, allocator,
density, relocation, projection, and workload matrix. The direct-crate feature
was default off and production unreachable. ADR 0049 later selected B5 as the
sole 64-bit production representation and made B4, the feature, and selection
scaffolding deletion inputs before 5b. The linked storage-kernel packet retains
the historical table and records the remaining B5 production admission gates.

DREAM-local incubation remains appropriate because DREAM is the only current
consumer and the representation is tied to `ExecutionWord`, RegionSet clocks,
and Fragment slots. Extraction to erly becomes appropriate only if a
representation-neutral owner API or another real erly consumer emerges.

## Historical unsafe ruling before selection

A custom compact dynamically sized owner requires allocation-layout and
pointer-provenance operations that safe Rust does not currently expose. The
joined tournament rules that an ADR 0009 representation split is not valid for
this kernel. Every available safe physical fallback fails a mandatory byte,
allocation, depth, or address-stability property. Calling that fallback the
same behavior would compare different process layouts and invalidate a common
production density and projection evidence set.

The retained direction was one canonical foundation representation. ADR 0046
explicitly extended ADR 0013's policy class to the separate RegionSet owner but
granted only evidence authority: one audited module could implement both
candidates behind the default-off direct
`dreamvm-term/unsafe-region-set-storage-tournament` feature. It granted no
production constructor, runtime consumer, release composition, or public SDK
surface. ADR 0049 used that evidence to select B5 and requires the B4 and
tournament surfaces to be deleted before production 5b. ADR 0009 continues to
govern swappable unsafe algorithms operating over the selected representation;
it does not authorize a structurally different safe RegionSet fallback.

The selected B5 production proof must include:

- exact rustc layouts, requested headers, padding, allocations, and empty,
  single, tiny, growth-boundary, 10,000-process, and 100,000-process ledgers;
- allocator-observed usable or reserved bytes beside requested bytes, so no
  container or allocator header disappears between the two ledgers;
- counter-based projection, append, allocation, and root-rewrite comparisons
  against the safe semantic prototype, plus a representative workload for the
  ADR 0009 threshold if that policy applies;
- allocation-failure injection before every publication point;
- property tests for exact-start shape, maximum-size objects, young and old
  relocation, cold slot reuse, stale generations, clock exhaustion, and
  cross-domain rejection;
- address-stability tests proving that old ranges live through rewrite and no
  stale direct word survives retirement;
- identical safe reference results, Miri on the unsafe kernel, provenance
  review, and the feature matrix required by the chosen ADR posture; and
- proof that direct projection performs constant work and zero `Arc`
  operations at every supported density.

ADR 0049 supplies the selection: B5 is the sole 64-bit production
representation. Before production authorization, delete B4 and the temporary
tournament feature. At atomic 5b cutover, delete these rejected composition
models, the semantic prototype placement, and any superseded descriptor
bridges in the same functional series. If the selected B5 implementation
cannot clear its production evidence, keep production unchanged and revise the
accepted design explicitly. Do not revive B4 or infer a different selection
from this historical packet.

## Reproduction

Run the focused owner proof:

```console
mise exec -- cargo test -p dreamvm-term --no-default-features \
  --features term-heap-kernel-migration \
  region_set_placement_candidates_expose_the_exact_remaining_tradeoff
```

Run the cross-crate process density packet:

```console
mise exec -- cargo run -q -p dreamvm-process \
  --example term_region_set_layout_packet --no-default-features \
  --features term-heap-kernel-migration
```

Both are load-independent structural measurements and need no quiet host.
