# Integrated collector and public-root tournament

## Outcome

This packet keeps four collector and public-root combinations alive. It does
not select a production collector:

- A generational moving collector with GC-rewritable root slots is the compact
  moving baseline.
- The same collector with Rust freeze authority and a call fragment proves a
  native call can allocate while a structural borrow is live. Collection waits
  for borrow release, then thaw integrates the escaped result.
- A nonmoving page collector with hybrid process pointers proves stable hot
  addresses and a structural borrow that remains live across collection.
- The same nonmoving collector with checked relative words is the fully safe
  representation control.

All four are private shadow kernels under `term-address-tournament`. They do
not change `Term`, the production arena collector, root enumeration, or public
projection APIs. The new collector module contains no `unsafe` block or
`allow(unsafe_code)` exemption. No host timing participates in this packet.

The useful result is a sharper trade:

- The moving arms reclaim the process hole and finish with 632 B of process
  payload, but copy 76 words, rewrite four roots and 34 graph references, and
  invalidate young-generation tickets.
- The nonmoving arms rewrite no roots or graph references and preserve one
  actual borrowed slice through forced sweep, but retain an 888 B process page
  with a 256 B reusable hole and require mark metadata.
- Freeze plus call-fragment authority is not free. It adds an exact fragment
  allocation, three-word integration, freeze and thaw transitions, and one
  deferred collection request. It supplies an ability that mutable root slots
  alone cannot supply safely.

This evidence is sufficient to reject several cross-product combinations. It
is not sufficient to choose moving or nonmoving storage for production.

## Reproduce

The packet uses deterministic counters and exact storage accounting:

```bash
cargo run -p dreamvm-term --example term_collector_packet \
  --features term-address-tournament
cargo test -p dreamvm-term --features term-address-tournament \
  collector_tournament --lib
```

The example prints every counter used below. The tests assert exact graph,
barrier, forwarding, mark, borrow, stale-ticket, and memory conservation.

## Candidate reduction

The full Cartesian product is not useful. These are the retained combinations:

| Candidate | Collector | Process address | Root and borrow authority | Distinct ability |
| --- | --- | --- | --- | --- |
| `moving_rewritable_slots` | Generational copying minor collection | Hybrid pointer | Mutable GC-rewritable slots; borrow ends before collection | Compact survivors and ordinary VM roots |
| `moving_freeze_call_fragment` | Generational copying minor collection | Hybrid pointer | Rust freeze; allocate into call fragment; release, thaw, integrate, collect | Native allocation while a process slice is borrowed |
| `nonmoving_hybrid_borrow` | Page mark and sweep | Hybrid pointer | Stable rooted structural borrow | Hot pointer access without movement |
| `nonmoving_safe_borrow` | Page mark and sweep | Checked relative | Stable rooted structural borrow plus allocation-generation ticket | Fully safe representation control |

The omitted combinations are dominated or invalid for this bounded question:

- A moving payload cannot preserve an ordinary Rust slice across collection.
  A pin, indirection handle, or freeze boundary would be a different authority.
- Rewritable slots add no value to a nonmoving collector when object addresses
  and root words do not change. Stable liveness tickets remain necessary.
- Freeze without a call-fragment destination forbids the allocation that makes
  native structural borrowing useful. The call-fragment arm subsumes it.
- Freezing a nonmoving page merely to preserve addresses duplicates what the
  page already guarantees. Rust still prevents mutation of the borrowed words.
- The prior address packet rejected checked relative resolution as the hot
  process default at 2.34x the hybrid checked-access cost. Selective copying
  would still rewrite offsets for compacted objects, so a moving relative arm
  adds no new root or collector ability here. It remains the safe control in
  the nonmoving arm, not a universal representation rejection.

Five owners require a three-bit space selector in the safe control: old,
young, literal generation one, literal generation two, and fragment. The
eight-byte word retains a 57-bit word index. The hybrid uses process pointers
and relative words for both literals and the fragment, matching the leader
from the address lifecycle packet.

## Exact workload

Every arm receives the same graph after construction:

- Nine root slots name a young root tuple, one old tuple, one young shared
  tuple, an interior young list tail, both exact literal generations, a
  fragment root, an interior fragment tail, and a call-result tuple.
- The young root tuple points to the old tuple, the shared young tuple, both
  literals, and the fragment root.
- The old tuple points to the head of a 32-cell young list. Root slot 3 and the
  shared young tuple point to cell 8. The remembered old-to-young edge is the
  only route to cells 0 through 7, so omitting the remembered-set scan breaks
  value conservation rather than only changing a counter.
- A separate 16-cell young list is allocated and unrooted. Collection must
  reclaim its 32 words and reject its stale ticket.
- Literal generation one retains a four-element tuple. Literal generation two
  retains a three-element tuple. Both remain separately attributable.
- The attached fragment retains 512 words. Its root tuple and 32-cell list use
  67 words, leaving 445 words of retained slack. A root points directly to
  fragment cell 8 to prove interior sharing.
- A two-element call-result tuple occupies three young words. Three candidates
  construct it directly. The freeze arm constructs those exact words in a
  call-fragment owner and integrates them before the common pre-collection
  snapshot.

The logical live graph contains 36 process objects and 79 process words, plus
35 external objects and 76 external live words. The total semantic live
payload is 155 words. Process storage initially retains 111 words because the
dead list occupies 32 words. External storage retains nine literal words and
the entire 512-word fragment owner.

## Exact authority behavior

### Moving mutable slots

The mutable root array is the complete public-root model for the forced minor
collection. The process borrow validates its three-word tuple extent, ends,
and collection proceeds. Four young roots are rewritten. The old root and four
external roots are preserved. A post-collection borrow reacquires the shared
tuple through its rewritten root graph.

Both pre-collection young tickets, one live and one dead, reject after the
young generation advances. This prevents a copied live object from making an
old ticket appear valid merely because its value still exists.

### Moving freeze and call fragment

The freeze arm holds an actual slice of the shared young tuple while it:

1. validates the borrow and enters one 16 B freeze token;
2. defers one collection request;
3. allocates a three-word call result in a separate 16 B fragment owner;
4. validates that the borrowed extent and words remain unchanged;
5. releases the borrow, thaws, copies three words into young storage, installs
   one root, and retires the fragment owner;
6. runs the same forced minor collection as the mutable-slot arm.

The fragment payload is 24 B. The owner is a 16 B `Box<[u64]>` value whose
payload is accounted separately. The arm performs three borrow validations:
before fragment allocation, while frozen after allocation, and after
collection through the rewritten root.

### Nonmoving structural borrow

Both nonmoving arms retain an actual Rust slice into the fixed young page while
mark and sweep runs. The collector reads word storage and mutates only disjoint
allocation and mark metadata. The rooted object is marked. After sweep, the
slice has the same address, the same three words, the same extent, and a valid
allocation-generation ticket.

The unrooted dead-list ticket has the same page generation but names an object
whose allocation bit was cleared, so it rejects as swept. This distinction is
important: nonmovement does not make stale roots valid forever.

The fully safe arm encodes all owners as checked space-relative word offsets.
The hybrid arm stores process addresses as integer execution words but resolves
them through safe range and slice checks. Neither arm uses unsafe Rust.

## Exact collection work

### Common graph work

| Counter | Moving arms | Nonmoving arms |
| --- | ---: | ---: |
| Live process objects traced | 36 | 36 |
| Live process words | 79 | 79 |
| Process fields scanned | 74 | 75 |
| Process reference fields scanned | 38 | 38 |
| External objects traced | 35 | 35 |
| External words traced | 76 | 76 |
| External fields scanned | 73 | 73 |
| External reference fields scanned | 32 | 32 |
| Literal generations traced | 2 | 2 |
| Literal words traced | 9 | 9 |
| Fragment live words traced | 67 | 67 |

The moving minor scans only the old tuple's remembered reference field, not its
immediate scalar field, which explains the 74 versus 75 process-field result.
Moving external marking performs 39 probes with four duplicate hits. The
nonmoving totals include external objects in the unified mark pass below.

### Generational moving work

Both moving arms perform the same forced collection:

| Counter | Exact result |
| --- | ---: |
| Root slots scanned / rewritten / preserved | 9 / 4 / 5 |
| Old-to-young barrier writes | 1 |
| Remembered entries scanned / rewritten | 1 / 1 |
| Young forwarding probes / inserts / hits | 38 / 35 / 3 |
| Young objects copied | 35 |
| Young words copied | 76 |
| Young words promoted | 0 |
| Survivor words | 76 |
| Old objects / words preserved | 1 / 3 |
| Graph references rewritten / preserved | 34 / 4 |

This is the first-survival minor pass, so all copied words remain survivors and
zero words cross a promotion threshold. A repeated-cycle packet is still
required before promotion policy can be judged.

### Nonmoving mark and sweep work

Both nonmoving arms produce the same collector work:

| Counter | Exact result |
| --- | ---: |
| Root slots scanned / rewritten / preserved | 9 / 0 / 9 |
| Process pages scanned | 2 |
| Mark probes / inserts / hits | 79 / 71 / 8 |
| Logical mark bits | 87 |
| Packed per-owner mark bytes | 15 B |
| Objects swept | 16 |
| Words reclaimed into holes | 32 |
| Coalesced reusable holes | 1 |

The mark-bit result covers every allocated object slot, including dead process
objects and all external owners. Fifteen bytes is the logical packed bitmap,
rounded separately for old, young, both literals, and fragment storage. The
shadow implementation uses `Vec<bool>` for convenience. Rust vector control,
capacity rounding, allocator metadata, and the traversal queue are excluded
because their layout is not the proposed page metadata format.

## Borrow, freeze, and stale-root work

| Candidate | Borrow validations / words | Release before collection | Survives collection | Freeze / thaw | Deferred collections | Fragment allocate / integrate | Stale accepted / rejected |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Moving mutable slots | 2 / 6 | 1 | 0 | 0 / 0 | 0 | 0 / 0 words | 0 / 2 generation |
| Moving freeze fragment | 3 / 9 | 1 | 0 | 1 / 1 | 1 | 3 / 3 words | 0 / 2 generation |
| Nonmoving hybrid borrow | 2 / 6 | 0 | 1 | 0 / 0 | 0 | 0 / 0 words | 1 / 1 swept |
| Nonmoving safe borrow | 2 / 6 | 0 | 1 | 0 / 0 | 0 | 0 / 0 words | 1 / 1 swept |

The nonmoving accepted ticket is the rooted borrowed object. Its rejected
ticket names the swept list. Moving rejects both old young-generation tickets.

## Exact value and sharing conservation

Each row below is identical before and after forced collection in every arm:

| Root | Value role | Checksum | Ordered digest | Small values |
| ---: | --- | ---: | ---: | ---: |
| 0 | Young root tuple | 148102 | 710549756501131025 | 98 |
| 1 | Old tuple and complete shared list | 3707 | 16165877015592359706 | 33 |
| 2 | Shared young tuple | 2890 | 11756427771973050127 | 25 |
| 3 | Young list tail at cell 8 | 2868 | 7106571759112440472 | 24 |
| 4 | Literal generation one | 4006 | 7420318456621088239 | 4 |
| 5 | Literal generation two | 6003 | 1386222469823740986 | 3 |
| 6 | Fragment root | 131496 | 986026401232547796 | 33 |
| 7 | Fragment tail at cell 8 | 96468 | 16233914602073770648 | 24 |
| 8 | Call-result tuple | 14003 | 16284274575833506099 | 2 |

The packet also checks seven execution-word equality relations both before and
after collection:

- root 0 field 0 equals root 1;
- root 0 field 1 equals root 2;
- root 2 field 0 equals root 3;
- root 0 literal fields equal roots 4 and 5 while decoding to distinct literal
  generations;
- root 0 fragment field equals root 6;
- the fragment list tail reached after eight cells equals root 7.

Thus value equality, root reachability, interior sharing, literal provenance,
and fragment sharing are conserved, not merely the aggregate checksum.

## Exact retained memory

Storage numbers are flat execution-word payload. Root and authority types are
reported separately. Rust allocator control metadata and work-queue capacity
are excluded.

### Common initial storage

| Item | Exact result |
| --- | ---: |
| Execution word | 8 B |
| Nine root slots | 72 B |
| One borrowed three-word extent | 24 B payload |
| One root ticket | 40 B inline |
| Slice plus root-ticket borrow authority | 56 B inline |
| Semantic live payload | 1,240 B |
| Retained storage payload | 5,056 B |
| Process live / retained / free | 632 / 888 / 256 B |
| Old page live / retained / free | 24 / 24 / 0 B |
| Young page live / retained / free | 608 / 864 / 256 B |
| Literal retained | 72 B |
| Fragment live / retained / slack | 536 / 4,096 / 3,560 B |

The young process page begins at 76 live words in 108 retained words, or
70.37 percent occupancy. The attached fragment begins at 67 live words in 512
retained words, or 13.09 percent occupancy. Fragment owner slack dominates the
total retained payload in every collector arm.

### Collector-specific storage

| Item | Moving slots | Moving freeze fragment | Nonmoving hybrid | Nonmoving safe |
| --- | ---: | ---: | ---: | ---: |
| Peak retained storage payload | 5,664 B | 5,664 B | 5,056 B | 5,056 B |
| Final retained storage payload | 4,800 B | 4,800 B | 5,056 B | 5,056 B |
| Final process retained / free | 632 / 0 B | 632 / 0 B | 888 / 256 B | 888 / 256 B |
| Final young page retained / free | 608 / 0 B | 608 / 0 B | 864 / 256 B | 864 / 256 B |
| Final process holes | 0 | 0 | 1 | 1 |
| Forwarding-table payload | 408 B | 408 B | 0 | 0 |
| Logical mark bitmap | 0 | 0 | 15 B | 15 B |
| Freeze token inline | 0 | 16 B | 0 | 0 |
| Call-fragment owner inline | 0 | 16 B | 0 | 0 |
| Transient call-fragment payload | 0 | 24 B | 0 | 0 |

The moving peak retains the old 108-word young page and its 76-word survivor
page simultaneously. The 408 B forwarding table is a separate array of one
machine-word slot for each of 51 young object slots; it is not hidden inside
the storage peak. The call fragment exists before the moving-copy peak, so its
24 B payload does not increase that maximum.

The nonmoving result does not claim that stable addresses are free. It retains
the 256 B hole, marks across both process pages, and pays logical bitmap state.
This packet proves the hole is coalesced and available, but it does not yet
prove a production allocator can reuse it cheaply.

## Judgment and next dependencies

No candidate wins every axis:

- Keep moving mutable slots as the compacting and ordinary-root baseline.
- Keep moving freeze plus call fragments as the credible native-borrow option
  when native code must allocate or produce an escaped result. Do not treat it
  as the default for calls that need no structural borrow.
- Keep nonmoving hybrid storage as the stable-address performance candidate.
  It combines the prior hot address leader with collection-stable borrowing.
- Keep nonmoving relative storage as the fully safe control and a possible
  cold or diagnostic backend. This packet does not overturn its prior hot
  access deficit.

The follow-on
[fragment ownership and retained-slack packet](term-fragment-tournament.md)
now closes the bounded manifest-release and escaped-subterm case. The next
collector packet must close the remaining evidence this graph leaves open:

- repeat minor collections through a real age and promotion threshold;
- vary old-to-young mutation rate and remembered-set density;
- allocate after sweep and prove hole reuse rather than only hole discovery;
- vary live density and hole distribution across several pages;
- carry the fragment packet's adoption and exact-integration policy into a
  production-shaped collector once fragment ownership exists;
- give call fragments nested references and more than one escaped root;
- compile-fail public borrow scopes that attempt to suspend, escape, mutate,
  or collect through the wrong authority;
- feed the same root and projection authority into generated-code access;
- only after counter evidence narrows the designs, add locality and allocation
  timing on a suitably controlled host.

These remain selection dependencies. This packet identifies leaders for
specific abilities, not a production collector winner.
