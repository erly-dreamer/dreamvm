# Term RegionSet owner placement candidates

Status: two inactive safe compositions measured and rejected, no production
selection

## Outcome

Neither arrangement of the current semantic `RegionSetOwner` components meets
all Slice 5b placement bounds. Boxing the complete owner preserves the selected
direct and cold indirection depths, but its 128 requested empty placement bytes
exceed the 40-byte cap. A lazy split reduces empty placement to 32 bytes, but
the deferred semantic storage adds a second structural allocation and one
pointer dereference to both paths.

Production authority remains unchanged. The candidate types are private to the
`term-heap-kernel-migration` proof, and the public proof facade exposes only a
read-only layout report. No `ProcessHeap`, process constructor, collector,
mailbox, or term holder can construct either candidate.

## Selection bounds

A selected pre-C3 placement must prove all of these together:

- one thin eight-byte handle inside `ProcessHeap`;
- no more than 40 requested empty out-of-line bytes;
- zero requested empty direct and cold backing bytes;
- no more than one structural owner-placement allocation in either empty or
  inhabited state;
- direct and cold-slot indirection depths no greater than two and three;
- zero direct-path `Arc` operations; and
- checked requested-byte density at 10,000 and 100,000 empty processes.

Depth counts pointer dereferences from the thin `ProcessHeap` handle through
the final direct word backing or cold slot page. Cold payload depth includes
the payload box after the slot page. Structural placement allocations exclude
direct word backing, attachment pages, and attached payloads.

## Concrete candidates

The boxed candidate is an eight-byte `Box<RegionSetOwner>`. Its placement is
the exact current 128-byte owner, which contains the 24-byte publication marker,
two 32-byte direct spaces, and the 40-byte cold directory.

The lazy-split candidate is an eight-byte box pointing to this actual safe Rust
composition:

```text
LazySplitRegionSetPlacementCore (32 bytes)
  PublicationTargetMarker                 24 bytes
  Option<Box<LazySplitRegionSetStorage>>   8 bytes

LazySplitRegionSetStorage (104 bytes)
  DirectProcessSpace young                32 bytes
  DirectProcessSpace old                  32 bytes
  ColdAttachmentDirectory                 40 bytes
```

The empty core has no storage box. Once direct or cold state exists, that box
becomes a second structural owner allocation and an intermediate dereference.

| Evidence | Boxed semantic prototype | Lazy-split semantic prototype | Bound |
| --- | ---: | ---: | ---: |
| Inline handle bytes | 8 | 8 | 8 |
| Empty placement requested bytes | 128 | 32 | at most 40 |
| Empty owner bytes, handle plus placement | 136 | 40 | at most 48 |
| Empty direct backing bytes | 0 | 0 | 0 |
| Empty cold backing bytes | 0 | 0 | 0 |
| Empty placement allocations | 1 | 1 | at most 1 |
| Inhabited structural placement allocations | 1 | 2 | at most 1 |
| Direct indirection depth | 2 | 3 | at most 2 |
| Cold-slot indirection depth | 3 | 4 | at most 3 |
| Cold-payload indirection depth | 4 | 5 | informational |
| Direct-path `Arc` operations | 0 | 0 | 0 |
| Selected | no | no | all bounds |

The boxed owner fails only the empty placement byte bound among the selected
criteria. The lazy split passes empty byte and empty backing bounds, but fails
the inhabited structural allocation and direct and cold depth bounds. It is
not selected merely because its empty density is lower.

## Empty-process density

The current safe 64-bit `Process` is 784 bytes and its `ProcessHeap` is 72
bytes. Replacing that heap with the 32-byte policy-plus-handle model leaves 744
inline bytes. Adding the exact out-of-line candidate placement gives these
checked requested totals:

| Model | One process | 10,000 processes | 100,000 processes |
| --- | ---: | ---: | ---: |
| Current safe process | 784 | 7,840,000 | 78,400,000 |
| Boxed semantic prototype | 872 | 8,720,000 | 87,200,000 |
| Lazy-split semantic prototype | 776 | 7,760,000 | 77,600,000 |

These values add Rust inline layout and requested placement bytes. They are not
allocator-rounded residency or RSS. The boxed candidate's actual empty owner
ledger proves zero direct and cold backing allocations. The lazy candidate has
no direct or cold storage at all while its optional storage box is absent.

## Remaining design requirement

Rearranging the current 24-byte marker, two 32-byte direct descriptors, and
40-byte cold directory cannot satisfy all bounds. The next candidate must
change the compact safe metadata or backing organization rather than merely
moving these same values behind another box. It still must preserve exact
owner and term-domain qualification, nonwrapping clocks, move stability,
constant-time exact-start validation, lazy cold storage, and complete requested
allocation accounting.

This result does not loosen a bound and does not select a raw-pointer or
`unsafe` shortcut. Any replacement remains an inactive proof until the same
layout report, ownership tests, and direct/cold path audit all pass.

## Reproduction

Run the focused owner proof:

```console
cargo test -p dreamvm-term --no-default-features \
  --features term-heap-kernel-migration \
  region_set_placement_candidates_expose_the_exact_remaining_tradeoff
```

Run the cross-crate process density packet:

```console
cargo run -q -p dreamvm-process \
  --example term_region_set_layout_packet --no-default-features \
  --features term-heap-kernel-migration
```

Both are load-independent structural measurements. They need no quiet host.
