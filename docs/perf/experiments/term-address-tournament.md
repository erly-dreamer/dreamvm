# Term address tournament

Status: first shadow packet, no production representation change

Date: 2026-08-03

## Outcome

Retain the hybrid as the next integrated proof candidate: process objects use
tagged pointers, while literal and attached-fragment objects use owner-relative
offsets. Retain the tagged-pointer arm as the access-cost control and the
fully checked relative arm as the safe backend. Reject a bounds-checked
relative resolution on every common process-object projection as the current
hot layout.

This is not a production selection. The packet does not yet prove moving
collection, root rewriting, fragment retirement, generated-code access, or
public Rust borrowing. No `Term`, collector, literal, or message representation
changes in this experiment.

## Current boundary

The shipped `Term` is one eight-byte tagged word. Its current common physical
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

Run the load-tolerant packet with:

```bash
cargo run -p dreamvm-term --example term_address_packet \
  --features term-address-tournament
```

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

The Criterion benchmark times the complete structural fold above. It does not
time a single synthetic pointer load, graph construction, allocation, or
counter recording.

```bash
cargo bench -p dreamvm-term --bench term_address_tournament \
  --features term-address-tournament -- --noplot
```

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

## Judgment and next dependency

- Retain tagged pointers as the upper access control. Do not select the pure
  pointer layout until a process, literal, and fragment owner contract proves
  provenance without a universal hot lookup.
- Retain relative offsets as the safe backend and relocation control. Reject
  repeated checked resolution for every hot process object in its current
  form. A borrow that validates a complete object extent once may reopen that
  cost result, but it must remain a real safe backend.
- Retain the hybrid as the leader for the next proof. Its process pointers must
  be tied to a run lease and collector region, and its relative literal and
  fragment words must be tied to exact-generation and attachment owners.

The next packet must add shadow relocation and rewriting for all three arms,
then exercise one literal-generation retirement and one fragment detach and
reattach. It also needs a generated-code projection using the same access
context. Until those authorities exist, this result narrows the tournament but
does not authorize a production migration.
