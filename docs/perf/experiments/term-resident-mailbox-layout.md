# Term resident mailbox layout tournament

Status: historical Slice 5c layout evidence; no attached schema selected;
production storage unchanged

## Outcome

ADR 0049 supersedes this packet's former Slice 5b selection claim. Slice 5b is
exactly heap-only `Heap(ExecutionWord)` and carries no dormant attached arm,
locator, tag, or size cost. The safe direct two-arm representation below was
the historical size and access-depth winner among candidates for a later Slice
5c schema:

```text
ResidentMailboxValue
  Heap(ExecutionWord)
  AttachedFragment(AttachedFragmentRoot)
```

On the supported 64-bit target, the value is 16 bytes with 8-byte alignment.
Nested in the historical common message shape with its 16-byte `MsgToken`
and outer message-or-signal variant, the complete entry was 32 bytes with
8-byte alignment. That equaled the production `InboxEntry` control at the
time of the tournament.
Both arms are inline, require zero per-message allocations and `Arc`
operations, and have zero pointer indirections from the queue entry to the
usable `ExecutionWord` or opaque attached root.

The historical candidate bounds are:

- exactly 16 bytes and 8-byte alignment for the closed resident value;
- at most 32 bytes and 8-byte alignment for the complete common entry,
  including token and outer-variant overhead;
- zero pointer indirections from the queue entry to either usable arm; and
- zero per-message placement allocations and `Arc` operations.

This is 5c historical layout evidence, not a selected physical schema or
production cutover. The candidate and token types exist only in a
migration-feature integration test. The test no longer treats the current
root-bearing resident inbox entry as the old control. The attached handle has
no constructor or projection. Only Slice 5c may select and open attachment
after its complete trace, quiescence, receiver-exit, retirement, reuse,
current-main layout, and density proofs pass.

## Exact nonowning attached-root locator

The proof-only `AttachedFragmentRoot` is the historical candidate's exact
resident nonowning locator, not authority carried by Slice 5b. It contains two
actual Rust fields:

```text
ExecutionWord                         8 bytes
NonZeroU64 attachment generation     8 bytes
```

The external execution word already carries the one-based attachment slot,
exact root word offset, and object kind. Resolution compares the locator's
distinct nonwrapping generation with the current generation of that slot before
it interprets the word. A reused slot therefore rejects an old locator. The
resident scope already supplies the exact receiver `RegionSetOwner`, and the
candidate slot retains the Fragment identity, root group, manifest, and backing.
Owner generation, Fragment identity, and owning capabilities belong to those
authorities and are intentionally not duplicated in every mailbox entry.

This model grants no authority. It cannot mint an external word, select a
generation, resolve a root, retain a Fragment, or retire a slot. The existing
56-byte `AttachedUnique` and 24-byte `RootId` remain proof authorities with
different jobs and are not stored in the candidate mailbox layout.

Rust uses the invalid zero value of the attached generation as a safe enum
niche. Consequently the ordinary direct enum remains 16 bytes rather than
adding a separate discriminant word. This is compiler-managed safe Rust, not
manual bit packing, a tagged pointer, or an unsafe union. The focused test
freezes the actual result for the pinned Rust toolchain and supported target
and fails loudly on drift. Niche use is measured implementation evidence, not
a portable ABI promise. A Rust compiler or target change must reproduce the
bound before production adoption.

## Measured candidates

The packet uses rustc 1.95.0 on `x86_64-unknown-linux-gnu`. Every byte below is
from `size_of`, `align_of`, or an actual `VecDeque::with_capacity` result.

| Candidate | Stored carrier bytes | Full entry bytes | Heap depth | Attached depth | Heap allocation | Attached allocation | Per-message backing bytes, heap / attached |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Direct closed enum, nested | 16 | 32 | 0 | 0 | 0 | 0 | 0 / 0 |
| Discriminant fused into outer entry | 16 | 32 | 0 | 0 | 0 | 0 | 0 / 0 |
| Box attached arm only | 16 | 32 | 0 | 1 | 0 | 1 | 0 / 16 |
| Box complete resident value | 8 | 24 | 1 | 1 | 1 | 1 | 16 / 16 |
| `Arc` complete resident value | 8 | 24 | 1 | 1 | 1 | 1 | at least 32 / at least 32 |

All rows have 8-byte alignment. The fused row has no standalone nested
carrier, so its carrier column is the maximum inline arm payload. It gains no
byte or depth advantage over the direct closed value and couples the logical
resident distinction to the outer signal variant.

The attached-only box preserves the 32-byte queue entry but adds one
allocation and dereference precisely to the arm whose backing already needs
cold owner resolution. The whole-value box shrinks the queue allocation by
eight bytes per capacity slot, then requests a 16-byte allocation per occupied
message and adds one hot-path dereference. Its occupied total is therefore
larger than the direct enum at every measured backlog.

The `Arc` row is an explicit losing control. The public standard-library API
does not expose its private allocation layout to safe code. The measured
32-byte backing is a lower bound containing the direct value and the two
unavoidable `AtomicUsize` owner counters; implementation padding or allocator
metadata may add more. The mailbox needs no shared owner at this level, so an
allocation, atomic final release, clone traffic if copied, and a dereference
buy no semantic capability.

## Queue-capacity amplification

The pinned `VecDeque` returned capacity exactly equal to each requested depth.
The table reports requested queue backing plus per-occupied-entry candidate
backing. It excludes the unchanged inline `VecDeque` header, allocator
metadata, rare signal boxes, live sequence-token payloads, and Fragment
storage, all of which are separate owners.

| Candidate and arm | 10,000 entries | 100,000 entries | 1,000,000-entry deep backlog |
| --- | ---: | ---: | ---: |
| Historical 32-byte `InboxEntry` control | 320,000 | 3,200,000 | 32,000,000 |
| Direct closed enum, either arm | 320,000 | 3,200,000 | 32,000,000 |
| Fused entry, either arm | 320,000 | 3,200,000 | 32,000,000 |
| Attached-arm box, heap arm | 320,000 | 3,200,000 | 32,000,000 |
| Attached-arm box, attached arm | 480,000 | 4,800,000 | 48,000,000 |
| Whole-value box, either arm | 400,000 | 4,000,000 | 40,000,000 |
| Whole-value `Arc`, either arm, lower bound | 560,000 | 5,600,000 | 56,000,000 |

The direct enum is the only nested closed value that matches the control at
all depths without allocating or adding a dereference. Flattening ties it but
does not improve it. The indirect rows make a smaller inline queue element
look favorable only by omitting their per-message backing.

## Attachment storage stays separate

The existing inhabited one-root Slice 4 fixture remains the physical backing
control. Its actual private owners report:

| Physical owner | Requested bytes | Allocations | Accounting relation |
| --- | ---: | ---: | --- |
| Attachment directory backing | 16 | 1 | table backing |
| Two-slot page backing | 48 | 1 | table backing |
| Occupied payload box | 128 | 1 | owns the sealed Fragment state |
| Empty tuple-and-cons manifest layout | 48 | 0 separate | embedded within the 128-byte payload |
| Fragment backing | 73 | 4 | separate retained backing |
| Physical cold total | 265 | 7 | `16 + 48 + 128 + 73` |

The 48-byte empty manifest is not added again to the physical total. Its
`Infallible` carrier batch requests no entry backing. The Fragment lifecycle's
73-byte observation is the same physical backing row, not another owner. This
separation prevents a favorable 32-byte queue result from hiding attachment
table, backing, or manifest cost.

## Historical 5c candidate disposition

The packet preferred the direct nested closed enum over its contemporary 5c
candidates. It keeps the ownership distinction typed, preserves a reusable
resident value at message, root, and receive handoff seams, matches the old
32-byte control, and reaches each usable arm without allocation or
indirection. ADR 0049 does not carry that preference forward as a selection:
5c must remeasure current main and accept its complete lifecycle and density
packet before choosing a schema.

The packet rejected the alternatives for this role:

- flattening gives identical layout and depth while coupling the value to the
  current outer entry variants;
- boxing only the attached arm gives identical entry size but adds attachment
  allocation and depth;
- boxing the complete value reduces only the queue's inline allocation and is
  larger once each occupied entry's box is counted; and
- `Arc` adds a stronger and costlier ownership law than a resident root needs.

A Boolean, side bitmap, parallel Fragment queue, manual union, raw pointer,
and tagged-pointer scheme were not candidates. They either reconstruct the
ownership distinction procedurally or violate the safe-Rust boundary.

## Reproduction

Run the candidate layout, depth, and `VecDeque` capacity packet:

```console
cargo test -p dreamvm-process --no-default-features \
  --features term-heap-kernel-migration \
  --test resident_mailbox_layout_packet -- --nocapture
```

Run the actual private attachment-table, payload, manifest, and backing
ledger:

```console
cargo test -p dreamvm-term --no-default-features \
  --features term-heap-kernel-migration --lib \
  execution_word::region_set::tests::inhabited_layout_and_density_ledgers_remain_disjoint_and_checked \
  -- --exact --nocapture
```

Both packets are load-independent structural measurements. The candidate
packet uses local historical token and control models; it does not re-export
or reconstruct the retired production `MsgToken`. A Rust or target change
that cannot reproduce the historical 16-byte value, 32-byte entry, and
zero-indirection bounds invalidates this evidence. Slice 5b does not depend on
the two-arm result. Attachment construction and schema selection remain
blocked until Slice 5c reruns current-main layout and closes its lifecycle and
density gates.
