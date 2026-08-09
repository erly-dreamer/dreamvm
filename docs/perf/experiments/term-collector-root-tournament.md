# Integrated collector and public-root tournament

## Outcome

The first stage of this packet keeps four collector and public-root
combinations alive. The follow-on stage exercises repeated promotion,
remembered-set density, real hole reuse, nested call fragments, and
compile-fail public authority. Neither stage selects a production collector:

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

## Production root-authority follow-through

The later production follow-through now supplies the root prerequisite this
packet intentionally left unchanged. `dreamvm-sched::root_inventory` is the
single semantic schema for running, `hibernate/0`, `hibernate/3`, and taskless
collection. The collector `Rootset` and arena poison diagnostic consume that
schema. Safe prediction instead uses an immutable exact-count plan over the
same typed segments, never a mutable visitor prepass.

Focused category fixtures record these exact admitted-slot totals:

| Lifecycle fixture | Safe compatibility | Arena | Extent or exclusion proved |
| --- | ---: | ---: | --- |
| Running | 18 | 16 | Two X and two Y slots examined; one immediate in each bank is excluded only by the arena admission rule; all fourteen shared and runtime categories are unchanged |
| `hibernate/0` | 4 | 2 | X0 and two Y slots examined; immediate X0 and one immediate Y slot are excluded by the arena rule |
| `hibernate/3` | 3 | 2 | Exactly the arity-two replacement X prefix; no Y or abandoned continuation |
| Taskless helper | 0 | 0 | No interpreter or native owner by type and owner-minted absence proof |

The counts are structural counters, not timing measurements. Collection checks
its single mutable enumeration category for category against the immutable plan
and refuses to expose a rootset to the mover on disagreement. When GC trace
delivery can mutate the collecting process, the safe path refreshes its plan
after delivery so capacity and comparison cover the same root-stable interval
as collection. The arena path performs no count plan, native-owner proof, or
inventory traversal until after the physical collection gate.
Off-heap inbox fixtures independently prove that message and sequential-trace
payload fragments do not enter either rootset. An exact O(1) inbox root count,
packed into the existing message-count word, reserves a large on-heap mailbox
in one allocation without reserving for a similarly large off-heap mailbox or
adding a per-process word. Category verification runs in every build; report
retention remains limited to tests and explicit observability.
The lifecycle unit fixtures instantiate both compile-time admission policies,
so the exact safe and arena totals remain covered even though workspace test
dependencies enable the production arena by default.

Both Slice 5a proof packets are now complete. The first performs that
enumeration through the representation-neutral category seal documented in
[term-root-category-seal.md](term-root-category-seal.md). It reserves one flat
category-major allocation, normalizes interleaved dictionary and inbox
providers, and retains typed zero authorities through collection. The
`Term`-specific legacy adapter reuses the verified allocation without copying
the slot list. Feature-gated counters make its enumeration, placement,
zero-proof, and inbox split work observable without a quiet host.

The second packet binds the same seal to one exact `RegionSetOwner` inside a
higher-ranked scheduler scan. Its weak-only identity and exclusive admission
perform shallow domain, generation, epoch, and exact-start checks without
granting projection, graph tracing, collection completion, or quiescence.
Production holders remain `Term` until the atomic Slice 5b conversion.

The arena tests also perform real moving collections and dereference every
mutable category afterward. The matrix covers running state, both hibernation
contracts, the hibernate caller stack and higher-order continuation, shared
rare process state, inbox terms and tokens, and taskless process roots. Zero
categories remain owner and lifecycle impossibility proofs rather than dummy
mutable slots.

The owner proof is deliberately wider than `Process`: exhaustive no-`..`
patterns cover `ProcessFlags`, `ProcessRareState`, `Inbox`, `ProcessImpl`, the
scheduler `Task` and resident `Pool`, `ProcessTable`, timer records and wheel,
and retained distribution records. Sealed zero authorities are minted by those
owners. The outer `ProcessKernel` mints running and hibernation authority only
after proving that the scheduler task does not share its pid with an opaque
Rust host or native fiber, and refuses taskless GC while either native owner is
resident. The move-only authority retains shared borrows of both registries
in the typed zero bundle through collection, while returning the process table
as a disjoint mutable borrow. The proof therefore cannot go stale before root
traversal or collection. `Resume` has an exhaustive raw-term visitor, but an
arbitrary host value or suspended coroutine stack is not falsely certified as
detached.

Reproduce the focused production checks with:

```bash
cargo check -p dreamvm-sched --lib --no-default-features --features beam
cargo test -p dreamvm-sched --features unsafe-arena root_inventory --lib
cargo test -p dreamvm-sched --features test-observability \
  --test gc_root_observation
cargo test -p dreamvm-sched --test root_inventory_ui
cargo test -p dreamvm-sched native_owner --lib
cargo test -p dreamvm-process --test offheap_msg_fragment
```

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
- Promotion age one minimizes repeated copy work but retains prematurely
  promoted garbage. Age three eliminates that slack in all three repeated
  workloads while copying and rewriting more surviving young structure.
- First-fit nonmoving allocation reuses every clustered hole request without
  page growth. Alternating eight-word holes require two new pages for the same
  request stream even though the sweep reclaimed more words than the stream
  requests.
- The nested call-fragment row reuses the RA-2 consuming authority and exact
  manifest owner. It integrates three roots, preserves seven cross-root alias
  relations, and releases one binary, resource, and literal entry exactly
  once.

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
barrier, forwarding, promotion, mark, sweep, hole reuse, borrow, stale-ticket,
fragment-release, and memory conservation. Feature-enabled doctests compile
the invalid public-authority examples and require each one to fail.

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

## Repeated-collection follow-on

The follow-on fixes four minor cycles and allocates the same 104 logical
two-word objects in every moving row. Twelve old anchor objects remain live.
A four-object cohort survives every cycle, another four-object cohort loses
its root after two cycles, and each cycle allocates twelve two-object mutation
chains. The workload changes how many old anchors publish those chains:

| Workload | Old-to-young edges per cycle | Barrier writes and remembered scans |
| --- | ---: | ---: |
| Sparse clustered | 1 | 4 / 4 |
| Balanced alternating | 4 | 16 / 16 |
| Dense scattered | 12 | 48 / 48 |

Every remembered entry names a real young edge. Each scan rewrites that edge
through the forwarding map. Four root slots are scanned on every cycle. One
root aliases the first remembered chain and another names an interior node of
the long-lived chain, so forwarding hits and alias conservation are exercised
rather than inferred.

Promotion age is the number of completed minor survivals required before a
copied object enters old storage. An age-one row promotes a one-cycle mutation
cohort immediately. Age two lets that cohort die young but promotes the
medium-lived cohort. Age three lets both die young and promotes only the
long-lived cohort.

### Repeated moving work

Visits are source objects, fields, and reference fields. Forwarding is probes,
inserts, and hits. Copy, promotion, and reclamation are execution words.

| Workload | Age | Visits | Forwarding | Copy | Promote | Reclaim | Root rewrites | Graph rewrites |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Sparse clustered | 1 | 16 / 16 / 10 | 21 / 16 / 5 | 32 | 32 | 176 | 7 | 10 |
| Sparse clustered | 2 | 24 / 24 / 16 | 30 / 24 / 6 | 48 | 16 | 188 | 10 | 16 |
| Sparse clustered | 3 | 28 / 28 / 19 | 35 / 28 / 7 | 56 | 8 | 196 | 12 | 19 |
| Balanced alternating | 1 | 40 / 40 / 22 | 45 / 40 / 5 | 80 | 80 | 128 | 7 | 22 |
| Balanced alternating | 2 | 48 / 48 / 28 | 54 / 48 / 6 | 96 | 16 | 176 | 10 | 28 |
| Balanced alternating | 3 | 52 / 52 / 31 | 59 / 52 / 7 | 104 | 8 | 184 | 12 | 31 |
| Dense scattered | 1 | 104 / 104 / 54 | 109 / 104 / 5 | 208 | 208 | 0 | 7 | 54 |
| Dense scattered | 2 | 112 / 112 / 60 | 118 / 112 / 6 | 224 | 16 | 144 | 10 | 60 |
| Dense scattered | 3 | 116 / 116 / 63 | 123 / 116 / 7 | 232 | 8 | 152 | 12 | 63 |

All rows perform 16 root-slot scans. Forwarding probes equal inserts plus hits,
and inserts equal copied objects. Every copied object receives one explicit age
check. All graph references reached in copied young objects require rewriting
in this workload; none names an already-old object. Four semantic comparisons
per row preserve logical ids and values while physical incarnations change.

### Repeated moving memory

The first collection begins with 704 B of payload in every row. Peak payload
holds old storage, complete young from-space, and copied destination words at
the same time. Final live and retained values include the stable old anchors.
Modeled forwarding slots charge one logical `usize` per young from-space
object at the largest pass; they are separate from payload. Physical map
structure and allocator overhead are unavailable, are reported as such, and
are not included in those slot-byte figures.

| Workload | Age | Peak | Final live | Final retained | Final slack | Final old / young | Modeled forwarding slots |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Sparse clustered | 1 | 864 B | 288 B | 448 B | 160 B | 448 / 0 B | 256 B |
| Sparse clustered | 2 | 896 B | 288 B | 352 B | 64 B | 320 / 32 B | 272 B |
| Sparse clustered | 3 | 896 B | 288 B | 288 B | 0 B | 256 / 32 B | 272 B |
| Balanced alternating | 1 | 1,216 B | 384 B | 832 B | 448 B | 832 / 0 B | 256 B |
| Balanced alternating | 2 | 1,088 B | 384 B | 448 B | 64 B | 320 / 128 B | 320 B |
| Balanced alternating | 3 | 1,088 B | 384 B | 384 B | 0 B | 256 / 128 B | 320 B |
| Dense scattered | 1 | 2,240 B | 640 B | 1,856 B | 1,216 B | 1,856 / 0 B | 256 B |
| Dense scattered | 2 | 1,600 B | 640 B | 704 B | 64 B | 320 / 384 B | 448 B |
| Dense scattered | 3 | 1,600 B | 640 B | 640 B | 0 B | 256 / 384 B | 448 B |

Age one is the copy-work leader, but its retained old garbage scales directly
with mutation density. Age three is the retained-memory leader in this bounded
survival distribution, but performs 24 to 75 percent more copy words than age
one and rewrites more roots. Age two is a middle control, not an automatic
winner. A production threshold needs real survival histograms, full-collection
interaction, allocation and locality cost, pause tails, and process-density
evidence.

## Multi-page nonmoving allocation follow-on

The nonmoving rows begin with four 64-word pages. Each page contains eight
eight-word objects. The live masks create clustered, alternating, or scattered
holes while keeping the page size, object size, and post-sweep requests fixed.
Each page contributes one duplicate root, so every row records four mark hits.
No root is rewritten.

After the actual sweep, first-fit allocation requests 24, 16, 8, 24, 16, and
8 words in that order. Hole search mutates the real free list, removes exact
fits, splits larger holes, and adds a page only when no current hole fits. The
packet pairwise asserts that every retained live object, every post-sweep
allocation, and every remaining hole occupies a valid disjoint page interval.

### Mark, sweep, and reuse work

| Workload | Live objects | Roots | Mark probes / inserts / hits | Mark visits, words / fields | Swept objects / words | Initial coalesced holes | Search probes | Reuses / words | Exact / split | Pages added / direct words |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Sparse clustered | 8 / 32 | 12 | 12 / 8 / 4 | 8, 64 / 56 | 24 / 192 | 4 | 6 | 6 / 96 | 2 / 4 | 0 / 0 |
| Balanced alternating | 16 / 32 | 20 | 20 / 16 / 4 | 16, 128 / 112 | 16 / 128 | 16 | 66 | 4 / 56 | 3 / 1 | 2 / 40 |
| Dense scattered | 24 / 32 | 28 | 28 / 24 / 4 | 24, 192 / 168 | 8 / 64 | 8 | 34 | 4 / 56 | 3 / 1 | 2 / 40 |

Every sweep visits all 32 initial objects. Every row performs six allocation
requests for 96 words. The sparse clustered row serves all work from holes.
The balanced alternating row reclaimed 128 words, more than the request
stream, but no eight-word hole can serve the first 24-word request. It grows by
two pages and performs 66 searches. This rejects aggregate free words as a
sufficient nonmoving-allocation policy.

### Nonmoving memory

| Workload | Root slots | Initial live / retained | Peak and final retained | Final live / free | Final pages / holes | Mark bitmap | Page metadata, initial / final | Peak hole metadata |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Sparse clustered | 96 B | 512 / 2,048 B | 2,048 B | 1,280 / 768 B | 4 / 2 | 4 B | 64 / 64 B | 96 B |
| Balanced alternating | 160 B | 1,024 / 2,048 B | 3,072 B | 1,792 / 1,280 B | 6 / 15 | 4 B | 64 / 96 B | 408 B |
| Dense scattered | 224 B | 1,536 / 2,048 B | 3,072 B | 2,304 / 768 B | 6 / 7 | 4 B | 64 / 96 B | 216 B |

Root slots charge one execution word for each scanned root, including the four
intentional duplicate roots. The bitmap is one bit per initial object. Page
metadata uses the exact 16 B shadow descriptor and hole metadata uses the exact
24 B shadow range. Vector, map, queue, allocator-header, capacity-rounding,
cache, TLB, and locality costs are unavailable and excluded. The packet reports
them as unavailable rather than assigning them zero cost.

Clustered first-fit is the bounded reuse leader. Alternating holes are the stop
condition for this naive first-fit shape: scan work and page growth remain high
despite sufficient aggregate free space. A later production-shaped tournament
should compare size classes, segregated fits, allocation cursors, or Immix-like
lines only after a selected object and page layout makes their metadata real.

## Nested call fragment and public authority

The call-fragment follow-on does not define another fragment state machine.
The narrow helper inside `fragment_tournament` owns construction and returns a
value-only summary through `collector_tournament`. It exercises the existing
consuming sequence:

```text
MutableBuilder -> Unique -> Attached -> Integrated -> Retired
```

The exact owner builds 29 words. Three nested roots jointly reach 25 words and
eleven internal references. Integration rewrites all three root offsets and
the eleven references while preserving seven cross-root alias relations. The
consuming builder performs no source copy. Attachment retains 232 B; exact
integration peaks at 432 B while source and destination coexist. The receiver
retains 200 B at the post-integration observation point, then retirement drops
that payload to zero.

One binary, resource, and exact-generation literal manifest entry transfers to
the integrated owner. Three release attempts produce three successes and no
duplicate. Four consuming authority transitions produce four stale-ticket
rejections. The combined provenance digest is
`10630722549510659123` before and after integration. Manifest metadata is
48 B.

The public shadow authority has feature-enabled compile-fail coverage for the
following exact contracts:

- a structural borrow cannot cross the modeled DREAM suspension or trap
  boundary, which requires owned `Send + 'static` state;
- structural borrows and freeze scopes cannot escape their owner and call
  scope;
- mutation and collection require exclusive mutable root-scope authority and
  conflict with a live structural borrow or freeze scope; and
- distinct bounded marker classes cannot be mixed at re-entry.

This makes no broader claim that Rust forbids arbitrary `.await` while an
ordinary borrow is live. Owned values pass the modeled suspension boundary,
and a matching process capability passes re-entry in the positive unit proof.
The marker classes are a compile-time control, not a proposal to mint one Rust
nominal type per runtime process. Two owners using the same marker still reject
an owner-id mismatch dynamically. Production re-entry additionally requires
VM identity, PID generation, directory generation, and owner epoch in that
capability.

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
- Keep promotion ages one, two, and three until a real survival distribution
  supplies the policy input. Stop age one for mutation-heavy churn when
  promoted dead retention grows as it does here. Stop a deeper threshold when
  repeated copy, root rewrite, and pause work exceed its retained-memory gain.
- Keep clustered first-fit only as the simple reuse control. Stop it as a
  general page policy at the alternating-hole result, where aggregate free
  words hide unusable extents and linear search work.

Together with the
[fragment ownership and retained-slack packet](term-fragment-tournament.md),
this follow-on closes the bounded repeated-minor, remembered-density,
multi-page reuse, nested multi-root call-fragment, exactly-once manifest, and
compile-fail public-authority dependencies. It deliberately does not turn
those ability leaders into a production collector selection.

The remaining dependencies are:

- carry the fragment packet's adoption and exact-integration policy into a
  production-shaped collector once fragment ownership exists;
- compare major/full collection, post-peak shrink, fragmentation under churn,
  pause tails, and lightweight-process density;
- replace unavailable allocator, cache, TLB, and locality costs with a
  production-shaped layout and controlled timing after counters narrow it;
- replace the bounded static re-entry marker with a production dynamic
  capability carrying VM identity, PID generation, directory generation, and
  owner epoch; and
- feed the selected root and projection authority into generated-code access
  in RA-6. That compiler-owned dependency remains outside this packet.

The moving and nonmoving graphs have different physical denominators, so their
absolute byte totals do not form a cross-row speed or density ranking. This
packet identifies leaders and stop conditions for specific abilities, not a
production collector winner.
