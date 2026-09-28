# Term address tournament

Status: Historical selection evidence. The shadow feature and packet source
were retired after B5 became the sole selected RegionSet representation.

Date: 2026-08-03

## Outcome

Retain the hybrid as the next integrated proof candidate. The lifecycle packet
preserves its lead after one process relocation, exact literal-generation
retirement, and zero-copy fragment detach and reattachment. Process objects use
tagged pointers, while literal and attached-fragment objects use owner-relative
offsets. Retain the tagged-pointer arm as the access-cost control and the
fully checked relative arm as the safe backend. Reject a bounds-checked
relative resolution on every common process-object projection as the current
hot layout.

This is not a production selection. The packet does not yet prove moving
collection policy, public root backing, fragment integration or retirement,
generated-code access, or public Rust borrowing. No `Term`, collector, literal,
or message representation changes in this experiment.

## Boundary at measurement

The measured `Term` was one eight-byte tagged word. Its common physical
objects are not one uniform owner-level heap:

- a process-region cons cell is a flat 16-byte pair of term words;
- every boxed payload has a 48-byte `Boxed` floor;
- `TupleElems` occupies 40 bytes in that box and holds up to four terms inline;
- process-local boxes use separate `Rc` allocations under `unsafe-arena`; and
- literal and detached cons and boxed cells use separate atomic owners.

The allocation payload sizes above are exact Rust layouts. They exclude
allocator and `Rc` or `Arc` control headers whose layout is not a Rust API.
The present detached representation has no flat fragment, manifest, or
attached-storage context. The shadow packet therefore gives all candidates
the same flat storage and changes only address encoding.

## Candidate encodings

Every candidate keeps an eight-byte execution word, the existing low primary
tags, one process storage owner, one literal storage owner, and one attached
fragment owner.

| Candidate | Process objects | Literal objects | Fragment objects | Hot provenance |
| --- | --- | --- | --- | --- |
| Tagged pointer | Absolute pointer | Absolute pointer | Absolute pointer | Not recoverable from the word without another range or owner contract |
| Relative offset | Space selector plus word offset | Space selector plus word offset | Space selector plus word offset | Exact fixed-space selection and checked slice access |
| Hybrid | Absolute pointer | Space selector plus word offset | Space selector plus word offset | Run-lease process ownership plus explicit immutable-space provenance |

The hybrid direction is deliberate. The common mutable process list keeps the
pointer control's direct access. Less frequent immutable literal and fragment
reads carry the owner selection needed for relocation, attachment, and exact
lifetime checks. The reverse hybrid would tax the common process path while
leaving immutable external provenance implicit.

No candidate performs a hash-table or range-table lookup during projection.
The tagged-pointer arm consequently reports its pointer owner as unclassified
instead of fabricating provenance.

## Fixed logical operation

The packet constructs one immutable directed graph and folds every value in
this order:

1. Project a three-slot process tuple.
2. Fold its 256-cell process list.
3. Project and fold one eight-slot literal tuple.
4. Project one attached-fragment tuple and fold its 64-cell list and scalar.

The graph has no fragment-to-process or literal-to-process edges. Each arm
produces checksum `173684`, ordered digest `727723286510832073`, and 329
decoded small values. Tests compare those results exactly and assert every
work conservation identity.

The retired packet source, exact counter assertions, and load-tolerant runner
remain available in repository history at the dated measurement revision. The
current crate has no address-tournament feature or executable packet.

## Exact work

All candidates occupy 656 storage words and encode 323 heap-reference words.
The complete fold classifies 654 terms, resolves 323
objects, loads 656 storage words, projects 320 cons cells and three tuples, and
decodes 329 small integers.

| Candidate | Pointer resolutions | Relative resolutions | Base selections | Bounds validations | Pointer loads | Relative loads |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Tagged pointer | 323 | 0 | 0 | 0 | 656 | 0 |
| Relative offset | 0 | 323 | 323 | 979 | 0 | 656 |
| Hybrid | 257 | 66 | 66 | 206 | 516 | 140 |

The relative backend validates an object start once and validates every safe
slice load. Its 979 validations conserve as 323 resolutions plus 656 loads.
The hybrid does the same only for one literal object and the attached fragment.
Its process pointer resolutions are classified by the hybrid encoding contract.
The pure pointer arm leaves all 323 owners unclassified because adding a range
lookup would measure a different candidate.

## Exact representation accounting

All three shadow graphs have the same retained payload. Context bytes are
active stack views, not bytes retained per term, object, or process.

| Item | Tagged pointer | Relative offset | Hybrid |
| --- | ---: | ---: | ---: |
| Execution word | 8 B | 8 B | 8 B |
| Graph owner inline | 56 B | 56 B | 56 B |
| Active access context | 0 B | 48 B | 32 B |
| Process storage payload | 4,128 B | 4,128 B | 4,128 B |
| Literal storage payload | 72 B | 72 B | 72 B |
| Fragment storage payload | 1,048 B | 1,048 B | 1,048 B |
| Total storage payload | 5,248 B | 5,248 B | 5,248 B |

The packet does not claim a memory winner because every word and flat object is
identical. It establishes that owner-relative addressing does not inherently
require per-object metadata. The active context cost is one fixed view over
the reachable spaces.

## Directional access benchmark

The retired Criterion benchmark timed the complete structural fold above. It
did not time a single synthetic pointer load, graph construction, allocation,
or counter recording. Its source and exact invocation remain in repository
history rather than in the maintained crate.

On the development host, the release build measured:

| Candidate | Estimate | Relative to pointer |
| --- | ---: | ---: |
| Tagged pointer | 390.81 ns | 1.00x |
| Relative offset | 912.84 ns | 2.34x |
| Hybrid | 494.48 ns | 1.27x |

The wall values are directional, not a quiet-host baseline. The exact work
packet is the primary evidence. The hybrid removes most of the universal
offset arm's added work and is 45.8 percent lower latency than that safe arm in
this operation, while keeping explicit provenance for immutable external
spaces.

## Fixed lifecycle operation

The second load-tolerant packet starts from the same logical graph and performs
one bounded authority sequence for each candidate:

1. Fold the complete graph through a private generation-bound access ticket.
2. Relocate the process storage, scan and copy its 516 live words, and examine
   its one root slot. Retain the old allocation until a stale access is rejected,
   then release it.
3. Evacuate the nine-word literal tuple into an exact nine-word process reserve,
   rewrite the process edge, advance the literal generation, reject the old
   access, and release the retired literal owner.
4. Detach the 1,048-byte fragment without copying it. Reject process access
   while detached, fold through the consuming detached owner, reattach that
   owner, reject the old attachment generation, and fold the complete graph.

The 32-byte access ticket is private experiment authority. It contains one root
word and process, literal, and attachment generations. It is not a proposed
public root layout. The nine-word process reserve makes literal evacuation
work and retained bytes exact; it is not a proposed per-process reserve.

Every complete fold before and after those transitions produces checksum
`173684`, ordered digest `727723286510832073`, and 329 small values. The
detached fragment alone produces checksum `133016`, ordered digest
`371053127644368643`, and 65 small values.

The rejected stale outcomes are exact and ordered:

1. old process generation after relocation;
2. old literal generation after evacuation;
3. process access while the fragment is detached; and
4. old fragment attachment after reattachment.

Reattachment consumes the detached owner, so a second detached access is not
representable in the shadow API.

## Exact lifecycle work

All arms perform four complete folds, one detached-fragment fold, one process
relocation, one literal retirement, one fragment detach, one reattach, and four
stale-owner checks. They copy and scan 516 live process words, classify 258
process-stored heap-reference words, scan one root, scan and evacuate nine
literal words, and rewrite the one literal edge. Fragment graph-copy work is
zero.

| Candidate | Relocation refs rewritten | Relocation refs preserved | Pointer range checks | Root result | Literal edge validation |
| --- | ---: | ---: | ---: | --- | --- |
| Tagged pointer | 256 | 2 | 258 | 1 rewrite, 1 range check | 1 pointer range check |
| Relative offset | 0 | 258 | 0 | 1 preserved | 1 relative decode |
| Hybrid | 256 | 2 | 256 | 1 rewrite, 1 range check | 1 relative decode |

The two preserved references are the literal and fragment edges. In the
hybrid they are distinguishable as relative words, so relocation does not
range-check them. The pure pointer arm checks every heap reference against the
old process range to find those that need rebasing. The relative arm preserves
both interior references and the root word, but the access authority still
advances so a call-scoped access cannot silently cross relocation.

Across successful and rejected accesses, every arm performs eight process
generation validations, seven literal generation validations, six fragment
state validations, and five fragment attachment validations. Earlier failures
short-circuit later checks. All four access attempts are classified as stale,
so attempts equal rejections and the four rejection families sum to that
total.

## Exact lifecycle memory

The table reports flat storage payload and the exact inline shadow types. It
excludes allocator and box control metadata, which Rust does not specify.

| Item | Tagged pointer | Relative offset | Hybrid |
| --- | ---: | ---: | ---: |
| Execution word | 8 B | 8 B | 8 B |
| Transient access ticket | 32 B | 32 B | 32 B |
| Detached owner inline | 24 B | 24 B | 24 B |
| Initial live payload | 5,248 B | 5,248 B | 5,248 B |
| Initial retained storage, including reserve | 5,320 B | 5,320 B | 5,320 B |
| Initial process evacuation reserve | 72 B | 72 B | 72 B |
| Retired process allocation peak | 4,200 B | 4,200 B | 4,200 B |
| Retired literal generation peak | 72 B | 72 B | 72 B |
| Detached fragment peak | 1,048 B | 1,048 B | 1,048 B |
| Peak retained storage | 9,520 B | 9,520 B | 9,520 B |
| Final live and retained payload | 5,248 B | 5,248 B | 5,248 B |
| Final reserve, retired, and detached bytes | 0 B | 0 B | 0 B |

The peak occurs while both 4,200-byte process allocations are retained during
stale-root validation. Literal retirement consumes the reserve and releases
the old 72-byte generation. Fragment detach changes authority, not total
retained bytes, and reattachment copies no graph words.

## Judgment and next dependency

- Retain tagged pointers as the upper access control. This packet proves their
  moving-process requirement: every process pointer and heap-bearing root must
  be found and rewritten, while external pointer edges need cold range
  classification. Do not select the pure pointer layout until its external
  owner contract avoids a universal hot lookup.
- Retain relative offsets as the safe backend and relocation control. Reject
  repeated checked resolution for every hot process object in its current
  form. Its zero-rewrite relocation result is real, but does not erase the
  prior 2.34x checked-access result.
- Retain the hybrid as the integrated proof leader. It pays the pointer arm's
  process-root and interior rewriting, avoids pointer classification for the
  external edges, preserves exact literal and attachment authority, and keeps
  zero-copy fragment movement. This packet does not select a moving collector.

The integrated
[collector and public-root tournament](term-collector-root-tournament.md) now
combines forced collection with multiple live roots, interior sharing, two
literal generations, attached-fragment retained slack, and safe structural
borrowing. It retains moving mutable slots, moving freeze plus call fragments,
nonmoving hybrid storage, and a fully safe nonmoving relative control. Fragment
manifest release, escaped-subterm retention, repeated promotion cycles, hole
reuse, and generated-code projection remain required evidence before either an
address representation or collector can be selected.
