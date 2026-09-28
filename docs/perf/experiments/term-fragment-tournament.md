# Fragment ownership and retained-slack tournament

Status: Historical selection evidence. The shadow feature and packet source
were retired after the selected Fragment and B5 boundaries became active.

Date: 2026-08-03

## Outcome

Retain three construction techniques for distinct jobs, but do not keep their
full Cartesian product:

- Exact flat owner-relative offsets lead when a sender-retained graph can be
  sized before emission. They use one payload allocation, have no capacity
  slack, and perform no seal relocation.
- Chunked segment-relative offsets remain the one-pass construction candidate.
  They pay segment allocations and tail slack, but uniquely prove zero-copy
  adoption of a self-contained escaped segment.
- Seal-time swizzling remains a control for an unknown-size builder that needs
  one exact flat published owner. It is dominated by exact construction when a
  sizing pass is available: it retains the chunked temporary storage and exact
  destination together, copies every word at seal, and rewrites every internal
  reference.

For the exact slack-heavy workload, retaining the whole attached fragment
keeps 784 words for a nine-word escaped value. Segment adoption keeps one
16-word segment, including seven words of tail slack, without copying the
value. Collector integration copies the nine live words, swizzles two internal
references, transfers the three live manifest entries, and finishes with nine
retained words and no slack. Segment adoption is the bounded-retention leader
when construction proves a self-contained segment. Exact live-subgraph
integration is the fallback when that partition does not exist.

Every arm was a private safe kernel. It changed neither `Term`, the mailbox,
process storage, the collector, nor the scheduler. It contained no unsafe Rust
and recorded no host timing.

## Archived evidence provenance

The retired executable printed every counter used below, and its focused tests
pinned the exact lifecycle and conservation identities. Git history retains
the packet source and invocation; the current crate has no Fragment-tournament
feature or executable.

## Exact graphs

Every graph contains atom words, interior aliases, and one live binary,
resource, and exact-generation literal manifest entry. The slack-heavy graph
also contains one dead entry of each kind after its escaped subterm becomes the
only root.

| Shape | Nodes | Fields | Live words | Internal refs | Manifest entries | Full aliases | Escaped words | Escaped aliases |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Tiny | 2 | 7 | 9 | 2 | 3 | 1 | 9 | 1 |
| Normal shared | 19 | 43 | 62 | 21 | 3 | 3 | 62 | 3 |
| Slack-heavy | 259 | 525 | 784 | 260 | 6 | 2 | 9 | 1 |

The tiny root names the same two-field object twice. The normal graph has two
tuples that share both a 16-cell list head and an interior tail. The
slack-heavy message root names the escaped object twice and also names a
256-cell dead list. Its escaped object names one interior object twice and has
no edge back to the message root or dead list.

The complete physical graph is validated at seal. Validation covers the root
offset, every object extent, every directed internal edge, and every external
word-to-manifest binding. Segment adoption repeats reachability validation
from the escaped root and proves that every reachable object is in segment
zero before the other segments are retired.

## Construction candidates

All sender-retained arms perform one source-to-builder copy. A sizing or seal
validation visit is not a second source copy. The swizzled arm performs an
additional builder-to-published-owner relocation at seal.

### Exact construction work

| Shape | Candidate | Sizing visits, nodes/fields | Source visits, nodes/fields | Seal visits, nodes/fields | Payload allocations | Source words copied | Seal words copied | Swizzles |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Tiny | Exact offset | 2 / 7 | 2 / 7 | 2 / 7 | 1 | 9 | 0 | 0 |
| Tiny | Chunked offset | 0 / 0 | 2 / 7 | 2 / 7 | 1 | 9 | 0 | 0 |
| Tiny | Seal-time swizzled | 0 / 0 | 2 / 7 | 2 / 7 | 2 | 9 | 9 | 2 |
| Normal | Exact offset | 19 / 43 | 19 / 43 | 19 / 43 | 1 | 62 | 0 | 0 |
| Normal | Chunked offset | 0 / 0 | 19 / 43 | 19 / 43 | 2 | 62 | 0 | 0 |
| Normal | Seal-time swizzled | 0 / 0 | 19 / 43 | 19 / 43 | 3 | 62 | 62 | 21 |
| Slack | Exact offset | 259 / 525 | 259 / 525 | 259 / 525 | 1 | 784 | 0 | 0 |
| Slack | Chunked offset | 0 / 0 | 259 / 525 | 259 / 525 | 5 | 784 | 0 | 0 |
| Slack | Seal-time swizzled | 0 / 0 | 259 / 525 | 259 / 525 | 6 | 784 | 784 | 260 |

Every arm writes one root offset and one owner-relative word per internal
reference. The seal-time arm first writes the same number of temporary node
handles, then consumes those handles while producing the final offsets. The
edge validation totals are 5, 24, and 266 for tiny, normal, and slack-heavy.

### Exact construction storage

| Shape | Candidate | Live words | Retained words | Slack words | Peak words | Published segments |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Tiny | Exact offset | 9 | 9 | 0 | 9 | 1 |
| Tiny | Chunked offset | 9 | 16 | 7 | 16 | 1 |
| Tiny | Seal-time swizzled | 9 | 9 | 0 | 25 | 1 |
| Normal | Exact offset | 62 | 62 | 0 | 62 | 1 |
| Normal | Chunked offset | 62 | 64 | 2 | 64 | 2 |
| Normal | Seal-time swizzled | 62 | 62 | 0 | 126 | 1 |
| Slack | Exact offset | 784 | 784 | 0 | 784 | 1 |
| Slack | Chunked offset | 784 | 1,040 | 256 | 1,040 | 5 |
| Slack | Seal-time swizzled | 784 | 784 | 0 | 1,824 | 1 |

The peak for seal-time swizzling holds chunked temporary storage and the exact
published owner together. These are flat execution-word payloads. Rust
allocator and vector control metadata are excluded.

Exact and seal-time-swizzled storage produce identical flat encoded words.
Chunked storage preserves every header, immediate, atom, and external identity
word. Its reference words may differ because they include a segment selector.
The tiny chunked graph happens to occupy one segment and therefore also has the
same physical words. Semantic proofs never require representation-specific
reference bits to match.

## Authority protocol

The shadow API defines consuming `MutableBuilder`, `Unique`, `Shared`,
`Attached`, `Integrated`, and `Retired` owner types. It exercises these exact
sequences:

```text
MutableBuilder -> Unique -> Attached -> Retired
MutableBuilder -> Unique -> Attached -> Integrated -> Retired
MutableBuilder -> Unique -> Shared -> Attached -> Retired
MutableBuilder -> Integrated -> Retired
```

Every transition method takes `self` by value. The old wrapper is therefore
unavailable after success, while its captured ticket remains usable only for a
negative stale-owner check. The direct transition is accepted only for a
consuming builder or a fresh, unpublished, proven non-aliased graph. A
sender-retained graph and a fresh but aliased graph are rejected before
construction. Every ordinary BEAM send arm where the sender retains the value
records exactly one source copy into transferable ownership.

Each state carries an owner ticket containing the owner id, generation, DREAM
VM id, state, and root offset. A transition consumes the prior owner, advances
its state, and rejects its captured ticket. All 2 to 6 stale checks in each
delivery arm reject. An attached shared fragment cannot integrate because no
single attachment owns the payload uniquely.

The shared arm initializes one atomic `Arc` count, performs one increment for
the second owner, and records two final decrements. Its manifest remains owned
by the common immutable payload. Retiring the first attachment releases no
manifest entry; retiring the final attachment releases all three exactly once.

Attachment, adoption, and same-owner integration validate the destination VM.
A VM-one fragment rejects direct attachment to VM two. The explicit cross-VM
boundary copies 62 words and acquires three new destination-owned manifest
entries, while retaining binary, resource, and literal origin provenance as
VM one. The source and destination owners each release their own three entries.
The destination attachment ticket names VM two, so it cannot be replayed in VM
one.

## Delivery comparison

The delivery cases are bounded ability proofs rather than every construction
and delivery cross-product.

| Delivery | Source copy | Receiver copy | Initial retained | Escaped retained/slack | Final receiver retained/slack | Peak words |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Tiny inline, 12-word envelope | 9 | 9 | 12 | 12 / 3 | 9 / 0 | 21 |
| Tiny attached exact fragment | 9 | 0 | 9 | 9 / 0 | 9 / 0 | 9 |
| Normal attached unique | 62 | 0 | 62 | 62 / 0 | 62 / 0 | 62 |
| Normal attached shared | 62 | 0 | 62 | 62 / 0 | 62 / 0 | 62 |
| Normal direct receiver, fresh | 0 | 0 | 62 | 62 / 0 | 62 / 0 | 62 |
| Normal explicit cross-VM copy | 62 + 62 | 62 boundary | 62 | 62 / 0 | 62 / 0 | 124 |
| Slack whole-fragment retain | 784 | 0 | 784 | 784 / 775 | 784 / 775 | 784 |
| Slack segment adoption | 784 | 0 | 1,040 | 16 / 7 | 16 / 7 | 1,040 |
| Slack collector integration | 784 | 9 | 784 | 784 / 775 | 9 / 0 | 793 |

The cross-VM row labels the second 62-word operation as a boundary copy, not a
same-owner receiver integration. It has two source-copy passes because it
creates two distinct transferable authorities on opposite sides of the VM
boundary.

Tiny inline delivery avoids a standalone fragment payload allocation, but its
12-word message envelope has three unused slots and an escaped result needs a
nine-word receiver integration. The exact attached fragment has one payload
allocation but performs no receiver copy and has the lower peak for this
escaped workload. Timing and allocator evidence are still needed to set an
inline threshold for short-lived messages.

The shared row delivers one immutable 62-word payload through two attachments.
Its 124 attached-word occurrences do not mean 124 unique retained words. The
storage owner remains 62 words until the final attachment retires.

## Escaped-subterm and manifest proof

The slack graph begins with six manifest entries. The three entries reachable
from the escaped nine-word graph are live; the binary, resource, and literal
entries reachable only from the discarded message graph are dead.

| Policy | Segments adopted/retired | Live entries transferred | Live releases | Dead releases | Duplicate releases |
| --- | ---: | ---: | ---: | ---: | ---: |
| Whole fragment | 0 / 0 | 0 | 3 | 3 | 0 |
| Segment adoption | 1 / 4 | 0 | 3 | 3 | 0 |
| Collector integration | 0 / 0 | 3 | 3 | 3 | 0 |

Adoption moves segment zero and its manifest entries into attachment authority.
Dropping the other four segments releases their three dead entries. The live
entries release only when the adopted attachment retires. Integration copies
the live graph, transfers its three manifest entries into receiver authority,
and drops the old owner, releasing the dead entries. Receiver retirement later
releases the transferred entries. Every release is guarded by an atomic
exactly-once probe. Attempts equal successes and duplicate attempts remain
zero.

A separate failed-builder proof records three entries, transitions
`MutableBuilder` directly to `Retired`, releases all three once, and rejects the
old builder ticket. This covers failure after manifest recording rather than
only successful retirement.

## Semantic conservation

Construction and delivery compare complete structural event streams, not raw
references. Each observation pins equality, ordering, hash, formatting, and
external-provenance digests, plus atom and external-kind occurrence counts.

| Value | Equality digest | Ordering digest | Hash digest | Formatting digest | Provenance digest | Aliases |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Tiny | 10621429859888524909 | 8850171594620039737 | 6062541436986954787 | 12586437495727370044 | 8571701527646620502 | 1 |
| Normal | 9763825153202263307 | 9608699361471900125 | 4797122538752024750 | 6466075121113553135 | 17786207413383055713 | 3 |
| Slack full message | 9512311436304361969 | 5187901314676169896 | 16414202800220302023 | 3180529598538833486 | 17609307178504179259 | 2 |
| Slack escaped value | 9723162533232669320 | 8691062417369644507 | 1113997430441706656 | 12144897821905391006 | 12101385933286265322 | 1 |

Every sender-retained delivery observes the sender before and after the send
and gets an identical result. Every post-delivery escaped observation matches
the pre-send escaped observation, including its interior alias and exact
binary, resource, literal generation, and origin-VM provenance. This is the
storage-level requirement for OTP message value semantics. The packet does not
replace mailbox ordering, selective-receive, signal, or differential tests.

## Exact metadata

The shadow metadata layouts are exact Rust layouts on the supported 64-bit
target:

| Item | Size |
| --- | ---: |
| Execution word | 8 B |
| Root offset, segment plus word index | 8 B |
| Manifest entry | 16 B |
| Segment descriptor | 16 B |
| Message owner plus root | 16 B |
| Process attachment owner plus root | 16 B |
| VM-bound owner ticket | 32 B |

Tiny and normal graphs have 48 B of manifest metadata. The slack graph has
96 B. The explicit cross-VM copy temporarily owns two independent normal
manifests and therefore peaks at 96 B of manifest metadata. Chunked tiny,
normal, and slack owners have 16 B, 32 B, and 80 B of segment descriptors
respectively. The shared arm additionally has one unspecified `Arc` control
allocation. The packet counts its logical atomic initialization, increment,
and decrements, but does not claim the implementation or allocator size of that
control block.

Payload live, retained, and slack figures are reported separately from root,
manifest, segment, message, process-attachment, ticket, and shared-owner
metadata. Rust allocator headers, vector controls and spare capacity, table or
queue capacity, and the shadow-only release probes are unspecified and excluded
from every payload and peak total.

## Dominated and invalid combinations

- Exact-size plus seal-time swizzling adds relocation after final offsets are
  already known. Exact offset construction subsumes it.
- Raw pointers into growing chunks can become stale. A chunked builder needs
  segment-relative or logical handles until publication.
- Per-object owner headers and a universal owner lookup add metadata or hot
  work without a new ability in this packet. Owner and segment context is
  fixed per access scope.
- A shared fragment cannot be integrated into one process. Copy a live graph
  or wait for proven uniqueness.
- Direct receiver construction from sender-retained or aliased input violates
  sender observation. It is rejected rather than optimized speculatively.
- Adopting a segment without proving that the escaped graph has no outgoing
  edge to discarded storage is invalid.
- Always retaining a fragment leaves the exact 775-word dead-retention problem
  exposed. Always integrating gives up the zero-copy 16-word adoption result.
- Inline storage is not a general large-message policy. The tiny control still
  needs threshold timing and workload distribution evidence.

## Production prerequisites

The collector follow-on reused this packet's protocol through a narrow
crate-internal helper rather than publishing another Fragment entry point. A
consuming exact builder created a 29-word nested call fragment, attached it,
and integrated three roots whose reachable union was 25 words. The integration
rewrote eleven references and three roots, preserved seven cross-root aliases
and exact provenance, transferred all three manifest entries, and released
them once when the receiver retired. The recorded results and public value-only
summary remain in the historical
[collector packet](term-collector-root-tournament.md#nested-call-fragment-and-public-authority).

The 200 B receiver-retained figure is observed after integration and before
retirement. Retirement reduces the call-fragment payload to zero. Peak payload
is 432 B while the 232 B source and 200 B receiver coexist.

No production integration should begin until these boundaries exist together:

- a selected execution-word and collector contract from the RA-1 tournaments;
- a real fragment header, root offset, segment descriptor, and manifest owner;
- a consuming builder API that distinguishes fresh, consumed, retained, and
  aliased source authority;
- mailbox and process `RegionSet` attachment with VM-bound owner tickets;
- binary, resource, and literal-generation lease transfer and unwind-safe
  exactly-once retirement;
- collection policy that measures escaped live words against retained capacity
  and chooses attachment, segment adoption, or integration;
- cross-VM boundary copying that externalizes VM-local identities without
  reclassifying their provenance;
- OTP differential coverage for send, selective receive, process exit,
  sharing, resource lifetime, and failure cleanup; and
- load-tolerant production counters before allocator, locality, atomic, and
  latency timing on a controlled host.

The packet's proof leaders were exact flat construction for known-size ordinary
sends, attached unique ownership for an ordinary retained sender, direct
receiver construction only for fresh or consumed builders, segment adoption
for a proven self-contained escape, and exact integration as the bounded-slack
fallback. These were integration candidates, not a production representation
selection.
