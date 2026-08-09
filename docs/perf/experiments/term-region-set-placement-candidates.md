# Term RegionSet owner placement candidates

Status: four inactive safe compositions measured and rejected, physical
selection blocked on exact-domain qualification and compact fallible backing
ownership

## Outcome

No physical `RegionSetOwner` placement is selected. The tournament found an
exact 40-byte core envelope, but no current safe composition meets the layout,
fallibility, address-stability, growth, and authority laws together.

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
  per-slot attachment generation;
- exact VM and term-domain isolation in an owner-bound scope;
- stable direct addresses between explicit stopped relocation transactions;
- constant-time exact-start and object-shape validation;
- independent young and old collection semantics with scalable growth;
- lazy cold storage, exact slot reuse generations, and Fragment backing plus
  manifest coownership; and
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

The current safe 64-bit `Process` is 784 bytes and its `ProcessHeap` is 72
bytes. Replacing that heap with the 32-byte policy-plus-handle model leaves 744
inline bytes. Adding the out-of-line placement gives these checked requested
totals:

| Model | One process | 10,000 processes | 100,000 processes |
| --- | ---: | ---: | ---: |
| Current safe process | 784 | 7,840,000 | 78,400,000 |
| Boxed semantic prototype | 872 | 8,720,000 | 87,200,000 |
| Lazy-split semantic prototype | 776 | 7,760,000 | 77,600,000 |
| Either 40-byte compact core | 784 | 7,840,000 | 78,400,000 |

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

## Exact next design dependency

Physical selection waits on one focused compact-storage-kernel tournament that
proves two joined properties without preselecting their mechanisms:

1. Authority qualification must be nonescaping and owner-bound to the exact
   resident or run authority and term domain. It retains that proof while the
   owner is borrowed, rejects a foreign VM or term domain, and mints no
   authority from merely coincident generation and epoch values. The domain
   cannot move to a global registry, scheduler side table, raw pointer, or
   uncounted process field. At minimum, compare an HRTB callback scope with a
   lifetime-branded RAII scope. Neither mechanism is selected by this packet.
2. Compact fallible backing ownership must preserve independent logical young
   and old semantics, lazy cold storage, exact per-slot generations, complete
   payload and manifest ownership, bounded constant-time projection, checked
   allocation and density bounds, and typed prepublication failure
   conservation. Direct addresses remain stable outside an explicit stopped
   relocation transaction. If relocation occurs, the old range stays valid
   through exact root and interior rewriting, then the new owner becomes
   visible and the old range retires. At minimum, compare three independent
   one-word owners with a unified or coallocated thin owner. Neither dynamic
   organization has yet been measured or rejected; the four safe compositions
   do not instantiate them.

The rejected unified standard `Vec` does not reject a purpose-built unified or
coallocated thin owner. That candidate still must prove that logical young and
old operations, lazy cold growth, direct relocation, projection depth,
allocation count, and density remain independent enough for the selected
contract.

The direct metadata tournament should compare the current byte per word with a
dense two-bit state. With a provisional counted 16-byte header, one, eight,
and 64 direct words plus two-bit metadata request 32, 88, and 544 bytes after
eight-byte layout rounding. Those are planning arithmetic, not a selected
header, capacity policy, or implementation.

Repository placement also remains open. DREAM-local incubation has the only
proven current consumer, while an erly-level primitive is appropriate if the
selected API is representation-neutral or another erly consumer needs the same
ownership and failure contract. Erly has no existing compact fallible owner to
reuse, and this packet does not preselect extraction in either direction.

## Unsafe ruling required before implementation

A custom compact dynamically sized owner may require allocation-layout and
pointer-provenance operations that safe Rust does not currently expose. Before
writing such a kernel, amend the relevant ADRs to answer this exact question:

- Is the compact RegionSet backing a canonical foundation representation, like
  ADR 0013's narrow term kernel, with one audited unsafe module and no
  structurally noncompliant safe fallback?
- Or is it a swappable performance algorithm governed by ADR 0009, requiring a
  default safe implementation with identical public behavior and a measured
  improvement of at least 20 percent?

The current ADRs do not automatically bless a new canonical allocation
kernel. The measured boxed-`Vec` fallback would retain the public API but fail
the production byte, allocation, and depth bounds. A policy proposal must
either provide another physically compliant safe reference or justify a
canonical representation under the applicable ADR rather than pretending that
fallback is equivalent.

Any later unsafe proposal must include:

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

Selection occurs only when one concrete candidate reports both numeric and
semantic success. At atomic 5b cutover, delete these rejected composition
models, the semantic prototype placement, and any superseded descriptor
bridges in the same functional series. If no kernel clears the evidence, keep
the production design unchanged and reopen the 40-byte bound only with a real
full-process compensation packet.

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
