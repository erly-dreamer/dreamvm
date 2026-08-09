# Term and heap kernel migration

## Status and decision

Status: Selected by the
[runtime architecture ceiling-removal plan](../../plans/runtime-architecture-ceiling-removal.md).

[ADR 0041](../../decisions/0041-separate-execution-words-from-term-ownership.md)
closes the term, heap, and Fragment contract. Build authority, the process
execution-word encoding, typed root inventory, external-manifest nucleus, and
exhaustive family classifier are mechanically proved. The proof words are now
inert `Send + Sync` bits while projection and mutation authorities remain
thread-bound. The proof-only consuming structural seal now implements nonempty
typed roots, exact coverage, complete reachability, acyclicity, bounded
iterative work, and exact temporary-memory evidence. The private term-only
`RegionSetOwner` core now owns its publication marker, two prototype direct
spaces, and an empty lazy cold directory, but has no installer or process-heap
embedding. The production RegionSet join, root adapter, concrete owner
descriptors, Fragment authority, and safe-backend joins named in this document
remain unimplemented gates.

This closes the physical-direction adjudication needed to begin the RA-1 and
RA-2 production vertical. It does not mark either plan lane complete.

DREAM will migrate to one 64-bit, copyable, non-owning execution word backed
by a compacting generational process heap, immutable transferable fragments,
and call-scoped Rust handles. Process-resident compound values use direct
addresses on the hot path. Attached fragments and exact-generation literals
use an owner-slot plus word-offset reference. Binaries, resources, and other
independently owned payloads remain external to the word heap and are retained
through an owner-level manifest.

That is the completed-kernel contract. The private execution word is `Copy`
and has no drop glue from its first production constructor. It is private inert
`Send + Sync` storage, not projection, lifetime, root, or mutation authority.
Transferable sealed Fragments use the distinct `FragmentStorageWord`. An
unmigrated family survives only inside a typed owner-level descriptor retained
by a `RegionSetOwner`, Fragment manifest, or exact literal owner. Resident
descriptor children are `ExecutionWord` slots; immutable descriptors use exact
Fragment or literal ranges in a separate owner type. A descriptor never retains
`Term`,
`OffHeapTerm`, `Any`, or a hidden process pointer. The execution word may refer
to that descriptor, but an owning value never enters a register, root, heap
field, message, spill, or stopped continuation.

This selects a semantic and storage contract. ADR 0041 freezes
`execution-word-v1`, `fragment-word-v1`, `object-header-v1`, `region-set-v1`,
`root-inventory-adapter-v1`, `fragment-v1`, `external-manifest-v1`, and
`owner-descriptor-v1`, including `persistent-map-store-v1`. It intentionally
does not freeze the heap growth table, promotion age, remembered-set
representation, object-start metadata encoding, HAMT engine, Fragment
integration threshold, or allocator. Those remain policy parameters to
measure in production-shaped code.

The
[execution-word holder and detachment inventory](execution-word-holder-inventory.md)
is the exhaustive C0 ledger for current holders, boundaries, temporary
bridges, owners, and deletion prerequisites. A production change that adds or
converts a holder updates that ledger in the same commit.

The selection adjudicates these packets against the current production paths:

- [term address tournament](../../perf/experiments/term-address-tournament.md)
- [collector and root tournament](../../perf/experiments/term-collector-root-tournament.md)
- [fragment tournament](../../perf/experiments/term-fragment-tournament.md)
- [Fragment structural seal](../../perf/experiments/term-fragment-structural-seal.md)
- [unique Fragment lifecycle](../../perf/experiments/term-fragment-unique-lifecycle.md)
- [runtime authority protocols](../runtime-authority-protocols.md)
- [runtime architecture ceiling-removal plan](../../plans/runtime-architecture-ceiling-removal.md)

No production execution-word constructor lands before the ADR, this design,
the holder inventory, and the `dreamvm-term` and `dreamvm-gc` scope contracts
agree. The proof-only constructors remain doc-hidden until that join.

## Why selection is now justified

The shadow packets were built to expose decisions, not to become a parallel
runtime. Their combined evidence, plus an inspection of the production term,
heap, collector, mailbox, and NIF paths, now distinguishes structural choices
from tunable policies. Another tournament over arbitrary shadow layouts would
mostly repeat questions that a real vertical must answer.

The selection rests on the following observations.

### Production structure

The current `dreamvm-term::Term` is an eight-byte tagged word, but the word is
an owner. Copying and dropping it dispatches per-object ownership work. A
process-local boxed value is an independent `Rc<Boxed>` allocation, and the
`Boxed` enum has a 48-byte floor before separately allocated payloads. Detached
and shared values switch to atomic ownership. This keeps the public value
convenient, but it makes register copies, roots, detached graphs, and mailbox
transport participate in object lifetime.

The arena path only moves cons cells. Boxed values remain individually stable
and a `Region` records each box address and shallow size in a ledger. Collection
builds address sets, traces mutable interiors, and relocates ledger entries
without relocating the boxes. The arrangement pays both tracing-collector and
per-object-owner costs.

The first cons allocation in a region reserves a slab of 4,096 cells, or 64
KiB. That physical granularity is disconnected from the process's 233-word
logical young-heap floor. The arena-enabled `ProcessHeap` also retains the
safe snapshot `Vec<Term>` fields while owning separate young and old regions.
These are fundamental process-density costs, not merely instruction-level
inefficiencies.

Process-local and shared terms are distinguished by a flag in address bit 48.
That relies on a current canonical-address assumption and is not a portable
ownership contract for future x86 address widths or other supported targets.
The migration must not reserve an address bit by assuming the allocator can
never return it.

The current process region is reached through a thread-local raw pointer. It
exists because a `Process` can move when its containing table rehashes while a
plain `Term` carries no storage lifetime. Stable indirection protects the
region allocation, but the thread-local ambient allocator and lifetime gap are
symptoms of the owning-word design. They are not part of the selected kernel.

### Collector and root structure

The production copying collector already proves that the runtime can rewrite
roots and move process-resident cons cells at a scheduler boundary. It does not
yet prove a complete moving object heap because boxes remain stable.

The scheduler now builds the current `Rootset<'_>` of mutable `Term` slots
through one typed `RootInventory`. Its category seal uses one
completeness-marked allocation and the `Term`-only adapter hands that allocation
to `Rootset` after rejecting holes. Running, `hibernate/0`, `hibernate/3`, and
taskless collection select lifecycle variants of the same schema. The schema
performs the X and Y immediate-word admission once before either collector
adapter sees a slot. Its mutable slots drive collection and the poison
diagnostic. An
immutable exact-count plan covers every typed segment after the arena's
physical collection gate, or before the safe collector's snapshot prediction.
The adapter checks its one mutable enumeration against that plan before a
collector can move anything. Exhaustive owner splits on
the process, interpreter, scheduler task and pool, process table, inbox, and
timer wheel make a newly retained field fail to compile until it is classified.
The outer process kernel additionally checks its native-fiber and opaque
Rust-host registries before minting the execution-owner authority required by
a running or hibernating scope. The move-only authority retains shared borrows
of those registries in the typed zero bundle through collection. The same split
returns the process table as a disjoint mutable borrow, so registry mutation
cannot make the absence proof stale while collection rewrites process roots.

The collector packet showed that a simple non-moving first-fit heap can retain
holes and perform poorly even when total free capacity is sufficient. Its
alternating-hole case searched 66 positions and allocated two more pages. That
does not reject every non-moving collector, but it rejects the proposition that
stable Rust borrows make a naive non-moving heap the low-risk default.

The same packet showed that survivor age is policy. Age one copied less in one
repeated-minor workload but promoted garbage early. Age three retained less
memory under bounded survival. Neither result changes whether objects are
represented as flat heap words and traced through exact roots.

### Message and detached ownership

Cross-scheduler delivery currently detaches a graph into per-node atomic
owners. On-heap delivery then copies that graph into the receiver's young
region. Off-heap mailbox mode retains the detached graph and excludes it from
process collection. The mailbox entry records which case it holds.

This preserves behavior, but it makes a message graph pay graph-shaped
ownership and often a second graph copy. A flat immutable fragment is the
natural owner for that same boundary. It can attach to a receiver, remain
outside the moving heap while selective receive scans it, and either be
retained, adopted, or integrated under an explicit policy.

The fragment packet supplies the missing lifecycle proof. A unique attached
fragment can transfer without copying. A shared fragment cannot integrate.
Exact live-subgraph integration bounds retained slack, and self-contained
segment adoption avoids copying when a chunk can be retained independently.
In the sparse graph case, retaining the whole owner kept 784 words for nine
live words; segment adoption retained 16; exact integration retained nine and
copied nine. The choice among those actions is measurable policy, while the
owner and manifest contract is common to all of them.

### Public Rust and NIF ownership

`dreamvm-nif::TermRef` already presents a call-scoped borrowed value, while
`OwnedTerm` is a detached, thread-capable owner. The Rustler shim's branded
call arena demonstrates useful compile-time properties: a root handle cannot
escape its call, become `Send`, or survive scope completion. Its current
backing stores owning `Term` values, so it is lifetime precedent rather than a
rewritable root implementation.

OTP 29.0.1 provides a production precedent for combining a moving process heap
with NIF borrows. A NIF environment allocates in the process heap while space
remains. When it needs more storage, OTP allocates a heap fragment rather than
moving the heap through live NIF borrows. Process-independent NIF environments
are also backed by heap fragments with off-heap ownership records. This breaks
the apparent tie between a moving collector and a non-moving heap for natural
Rust structural borrows: movement can be frozen for one call while allocation
continues in a call fragment.

## Adjudication

| Component | Disposition | Evidence and consequence |
| --- | --- | --- |
| Eight-byte execution word | Select | It preserves register, stack, spill, and ABI density. Every tournament arm met this requirement. |
| Owning `Term` clone and drop | Reject | It spreads refcount, destructor, and graph ownership through the hottest value operation. |
| Direct process addresses | Select | They are the projection leader and avoid a lookup on ordinary list and tuple access. They remain valid only under an exclusive run and root scope. |
| Full relative addressing | Retain as safe diagnostic control | It is relocation-safe and useful for validation, but the fixed-fold packet measured it at about 2.34 times the tagged-pointer arm. It must not become a second production representation. |
| Hybrid process and external addressing | Select | The packet measured it at about 1.27 times the tagged-pointer arm while preserving relocation and retirement for literals and fragments. V0 now fixes the exact 28-bit slot and 33-bit word-offset fields. |
| Address-bit ownership flags | Reject | Bit 48 is an allocator and architecture assumption, not durable provenance. |
| Per-object `Rc` or `Arc` boxes | Reject for heap objects | They add allocation, owner traffic, a 48-byte enum floor, and collector ledgers. External byte and resource payloads may still use appropriate shared owners. |
| Flat headered word objects | Select | They give the collector one layout, let generated code project fields directly, and align allocation cost with words rather than Rust enum size. |
| Compacting generational heap | Select | It matches direct process addresses, removes holes in bulk, and extends the production cons-moving collector. |
| Naive non-moving first-fit heap | Reject | The shadow fragmentation case retained holes and grew despite sufficient aggregate free words. |
| Non-moving relative collector | Retain as an oracle, not a runtime mode | It remains valuable for checking rewrites and diagnosing movement bugs. Keeping it as a general production backend would preserve a permanent dual kernel. |
| `ProcessHeap`-owned safe object blocks | Retain as the algorithmic reference backend | Stable `Box<[u64]>` values or safe chunks can own the same flat objects and expose the identical word and public API. This replaces the old owning-`Term` control; it is not another representation. |
| Fixed promotion age | Defer to measurement | The survivor packet showed a copy-versus-retention tradeoff, not a universal winner. |
| Exact flat unique fragments | Select as default builder | Known-size construction has no seal rewrite and gives exact ownership and root offsets. |
| Chunked segment-relative fragments | Select for unknown-size construction | One-pass construction and self-contained segment adoption avoid whole-owner slack without requiring a sizing pass. |
| Pre-seal builder normalization | Retain only as a bounded fallback | It is useful when neither sizing nor chunk-relative construction is possible, but it must finish before the consuming structural candidate. Seal itself remains zero-copy. |
| Shared-fragment integration | Reject | Integration mutates ownership and rewrites roots. A shared owner must remain immutable until its last attachment retires. |
| Call-scoped root handles | Select | They are natural Rust, prevent escape, and hide execution words and storage tables from public code. |
| Global movement freeze for NIFs | Reject | Only the calling process heap is frozen. Other processes and scheduler threads continue normally. |
| Call-fragment allocation while borrowed | Select | It preserves structural borrows and matches OTP's established NIF environment strategy. |
| Universal object table or owner lookup | Reject on the process hot path | Process list and boxed projection must not add a table lookup, lock, refcount, or allocation. External-space resolution may consult the process's validated attachment table. |

## Selected kernel contract

### Execution word and access context

In the completed kernel, the process execution word is exactly 64 bits,
copyable, non-owning, no-drop, and `Send + Sync`. Copy and drop do not retain,
release, trace, or allocate. The word is inert storage: moving it to another
thread grants no ability to decode a public term, derive pointer provenance,
validate an external owner, or mutate process state. Running and stopped
process storage uses it only through an exact thread-bound projection or
mutation authority. The word encodes one of these semantic classes:

- an immediate value;
- a direct address to a process-heap cons cell or headered object;
- an external-space reference consisting logically of a validated owner slot
  and a word offset; or
- a reserved forwarding or internal non-value state that cannot escape the
  collector or interpreter boundary that owns it.

The exact partition is `execution-word-v1`, currently proved by one
feature-gated authority in `dreamvm-term`:

| Bits `[2:0]` | Execution class | Payload |
| --- | --- | --- |
| `000` | Direct process boxed object | Complete eight-aligned address |
| `001` | Direct process cons | Complete eight-aligned address |
| `010` | Small integer | Signed i61 |
| `011` | Atom | Canonical 24-bit registry index, upper payload zero |
| `100` | External boxed object | 28-bit owner slot plus 33-bit word offset |
| `101` | External cons | 28-bit owner slot plus 33-bit word offset |
| `110` | Special | Exact nil or interpreter-private non-value code |
| `111` | Heap control | Rejected as an execution value |

```text
execution-word-v1: 000=direct-boxed,001=direct-cons,010=i61,011=atom24,100=external-boxed,101=external-cons,110=special,111=heap-control-invalid
execution-word-external-proof-v0: owner-slot=28,word-offset=33,table-generation=u64,global-replacement-epoch=u64
region-set-v1: owner-generation=u64,scope-epoch=u64,slot-attachment-generation=u64
fragment-coordinates-v1: segment-id=1..=268435455,word-offset=0..=8589934591,word-count=0..=8589934592,range=first+len<=segment-words<=8589934592
object-header-v1: control=3,kind=8,payload-words=50
object-kinds-v1: 01:tuple,02:float,03:big-int,04:ref,05:magic-ref,06:fun,07:port,08:resource,09:pid,0a:flat-map,0b:hamt-map,0c:binary,0d:bit-binary,0e:match-context,0f:native-record
owner-descriptor-families-v1: 80:cons,81:big-int,82:float,83:ref,84:magic-ref,85:fun,86:port,87:resource,88:pid,89:tuple,8a:flat-map,8b:hamt-map,8c:binary,8d:bit-binary,8e:match-context,8f:native-record
```

Heap-control bits `[5:3]` select header `000`, forwarding `001`, uninitialized
`010`, or free `011`; `100..=111` are reserved and rejected. Headers use bits
`[13:6]` for the exact kind and `[63:14]` for a 50-bit payload-word count. The
maximum object including its header is `2^50` words, which is the existing
`2^53`-byte 64-bit heap ceiling. Forwarding offsets are also restricted to 50
bits and checked against actual to-space. Uninitialized and free words require
canonical zero payloads.

Object kinds `0x01..=0x0f` describe only flat word-heap objects. The
`0x80..=0x8f` codes classify family-specific owner descriptors outside process
and Fragment storage. They do not prefix an opaque owning `Term` payload inside
that storage. There is no generic legacy kind that can hide which family still
owes projection, copy, scan, or manifest work.

Direct encoding records the pointer address with Rust's strict-provenance
`addr` operation. It does not expose allocation provenance. An owner-minted,
lifetime-branded process scope first validates the address against an exact
object start in a live block and then derives the pointer from that block's
base with `with_addr`. Structural word decoding alone can never dereference.
All address bits, including bit 48 and every higher bit, remain payload.

The external field admits slots `1..=268435455` and offsets
`0..=8589934591`, or 64 GiB per owner segment. The current V0 safe proof pairs
that word with a surrogate table generation and one global replacement epoch.
It proves stale proof-ticket rejection, but it does not implement the
production RegionSet clock model. The selected `region-set-v1` instead
requires distinct full-width, nonzero, nonwrapping owner generation, scope
epoch, and per-slot attachment generation outside the hot word. The term
domain and Slice 4 owner now provide those separate clock seams and independent
exhaustion terminals. Guarded installation rejects each stale authority before
slot publication. Slot reuse is sound only after a major or
explicit full trace of roots, reachable process interiors, descriptor children,
attached handles, manifests, and native statepoints followed by typed
quiescence proves no old word survives.

The selected migration feature is explicitly a 64-bit pointer contract.
Selecting it on another pointer width fails with one feature-scoped diagnostic.
The current default representation and default target support are unchanged;
DREAM does not grow a second migration encoding for a narrower host.

Immutable Fragment segments use the distinct private `fragment-word-v1`
schema and `FragmentStorageWord` type. That type is also exactly 64 bits,
`Copy`, and no-drop, but it is never a process execution value. At
term-bearing positions it reuses canonical small-integer, atom, nil,
external-boxed, and external-cons bit patterns. Its external payload instead
names a one-based 28-bit local segment plus a 33-bit word offset in the same
backing. Direct-boxed, direct-cons, and interpreter non-value states are
invalid. Fragment object storage reuses `object-header-v1`, but a sealed
segment rejects forwarding, uninitialized, free, reserved, and noncanonical
control words.

`SegmentId` is checked and one-based in `1..=268435455`. `WordOffset` is
checked in `0..=8589934591`. `WordCount` is checked in
`0..=8589934592`: zero represents an empty range, while `2^33` represents a
complete 64 GiB segment from offset zero. Range validation uses checked
arithmetic and requires `first + len <= segment_words <= 2^33`. A 33-bit word
offset therefore continues to name a stored word, while the count type can
represent the exclusive end of a full segment.

The production mutable `Building` owner remains unpublished. Its complete seal
validates every root, local edge, segment bound, exact object start, boxed or
cons shape, descriptor, and manifest entry before producing an immutable
`Send + Sync` `SealedFragmentBacking`. The selected concrete carriers must
satisfy that transfer law. Reusing bit patterns does not permit conversion
between `FragmentStorageWord` and `ExecutionWord`. Neither an unsafe wrapper
nor a raw integer buffer may bypass the owner-qualified projection and lifetime
contract.

#### Proof-only consuming structural seal

The next C1 precursor proves local graph structure without minting a production
Fragment owner. It consumes an unpublished structural candidate containing
segment buffers, exact published extents, an exact object-start ledger, and a
root-location table. Segment IDs must be the dense one-based range `1..=S`, but
the candidate may supply that range in any order. Seal normalizes it and rejects
gaps or duplicates. Success returns an immutable structurally sealed proof and
its exact 592-byte report as separate values; failure consumes and drops the
input storage. Neither side is `Building`, `SealedUnique`, or a public term
carrier. The precursor carries no VM identity, owner generation, external
manifest, `RegionSetOwner`, transfer, attachment, integration, or GC authority.

Every root-table entry is one exact private 64-bit packed
`FragmentRootLocation`:

```text
FragmentRootLocation = SegmentId + WordOffset + RootShape(Boxed | Cons)
```

The table is nonempty and immutable after seal. A root location is typed
metadata, never a raw or synthetic `FragmentStorageWord`, and occupies no word
inside a segment. Internal packing may reuse the local-reference field
allocation, but there is no cross-type conversion. A boxed root points at the
exact header word of an admitted object. A cons root points at the first word
of an exact two-word cons cell. Immediate `OwnedTerm` values remain the
`Inline(PortableImmediate)` arm and do not create a root-only Fragment.

The structural graph obeys these laws:

- every published word belongs to exactly one initialized admitted object;
- every initialized object is reachable from the union of exported roots;
- repeated roots and shared descendants preserve valid DAG sharing;
- a self-edge, same-segment cycle, or cross-segment cycle fails seal; and
- allocation capacity beyond a segment's published extent may remain unused,
  but no initialized word or object may remain there, and an initialized
  orphan, overlap, gap, or unclaimed word inside the extent may not.

The first scanner set is closed to two layouts. A cons cell has exactly two
term-bearing words. A tuple has one canonical `ObjectKind::Tuple` header whose
payload count is its arity, followed by exactly that many term-bearing words.
The structural decoder's other `ObjectKind` values are reserved schema inputs,
not admitted layouts. Each remains rejected until its exact immutable field and
descriptor scanner joins this contract.

Seal first validates the segment and object ledger, exact coverage, canonical
words, roots, and every local target's bounds, object start, and shape. It then
performs iterative tri-color traversal from the root union. An edge to gray is
a cycle; an edge to black is valid sharing. After traversal, the visited-object
count must equal the published-object count. No algorithm in this path recurses
through the native call stack.

For `S` segments, `W` published words, `E` local edges, and `R` roots, seal is
`O(S + W + E + R)`. A layout pass and reachability pass may examine an edge
twice without changing that bound; the observer reports both counts rather than
hiding the constant factor. The candidate reuses its builder object-start
ledger. Tri-color state and an explicit traversal worklist are temporary.
Successful seal moves or freezes segment and root buffers and performs zero
payload-word copies and zero swizzles.

The initial candidate discards its builder ledger, dense validation lookup,
object metadata, adjacency, root targets, colors, and worklist after successful
seal. Slice 2 retains a private
`SealedFragmentSegment` with normalized identity, exact extent, the unchanged
word allocation, and a compact O(1) exact-start and boxed-or-cons shape index.
The tuple-and-cons index assigns two bits to every published word: none, tuple,
cons, or reserved. Validation consults that start kind before decoding tuple
header and arity or checking cons extent. An interior payload therefore cannot
forge a start. Its 16-byte index owner requests exactly `ceil(W / 4)` bytes per
segment, with at most three padding positions, and the complete segment record
is 56 bytes on the supported 64-bit target. This dense encoding is private and
may later yield to a measured sparse, paged, or hybrid representation without
weakening root typing, complete reachability, acyclicity, exact object coverage,
or O(1) validation. The lifecycle consumes the proof into the named
`CompactTupleConsBackingV1`, enforces its 512-segment and `2^24`-word stride,
and revalidates each root against that retained index without copying or
swizzling payload words.

`StructuralFragmentSealSuccess` owns the proof and report only at the return
boundary. Splitting it leaves no report, work counter, or temporary allocation
inside the proof. The minimum unique lifecycle joins only the proof and derives
exact live bytes from the retained segment records, word capacities, packed
indexes, and roots. After selecting the VM-wide nonwrapping Fragment generation
and before registering the lifecycle, it moves the complete nonempty root table
into a move-only `RootGroup`. Each owned opaque `RootId` carries a weak protocol
domain stamp, that generation, and a checked nonzero ordinal. Resolution rejects
same-domain IDs from another generation and equal-generation IDs from another
domain before ordinal lookup, then rechecks the exact start and shape. It
borrows the ID and performs no weak upgrade, allocation, lock, registry lookup,
atomic operation, or counter update. A stale ID retains neither domain state
nor backing, and the ID alone grants no storage or projection authority. VM
term-domain publication and private guarded RegionSet attachment are now
implemented through Slice 4. Production and mailbox attachment remain closed.

Structural failure accounting records consumed candidate storage and temporary
state. It owns no lease and therefore records no manifest release or
`fragment-v1` retirement. The later production join consumes this structural
proof together with VM and owner identity and an exact manifest. Failure of
that real `Building` owner separately follows the exactly-once manifest
retirement law.

Each `object-header-v1` kind has one logical shape with statically typed
resident and sealed-immutable scanner instantiations. The resident scanner
yields mutable `ExecutionWord` slots and external descriptors. The immutable
scanner validates `FragmentStorageWord` fields and manifest-backed descriptors
without manufacturing a process word or a collector root.

`VmTermContext` and `RegionSetOwner` remain distinct:

- `VmTermContext` interprets atoms, local identities, literal generations, and
  other VM-semantic values.
- `RegionSetOwner` validates and retains the mutable process heap, attached
  fragments, literal owners, and external payload leases that the word may
  reference.
- A non-cloneable exclusive execution/collection authority grants mutation of
  one exact process, owner generation, scope epoch, and root scope. C1/V1a can
  mint that abstract
  authority from the current scheduler's exclusive mutable task/process
  boundary; C3's production `RunLease` later becomes its sole mint.
- A public root scope grants only call-bounded semantic projection and
  construction, never direct access to a raw word or owner table.

The backend-neutral `RegionSetOwner` storage and projection core belongs in
layer-4 `dreamvm-term`. Layer-6 `dreamvm-gc` embeds exactly one owner in
`ProcessHeap` and selects allocation and collection policy. V1a replaces the
safe young and old vectors and old `HeapRegions` authority atomically in slice
5b. It never
adds an eight-byte owner beside them. The owner cannot live in
`ProcessRareState`, a scheduler table, or a PID-indexed table.

Every owner has fixed hot process-space authority. Attachments and deferred
descriptors use lazy paged cold storage. The current by-value process can use a
lazy move-stable owner allocation; a boxed C3 resident can reopen an inline
owner. Those placements, exact 48-byte and 64-byte controls, page geometry, and
tiny-fragment layout remain private measured choices.

Three nonzero, nonwrapping clocks are separate types and authorities:

- `RegionOwnerGeneration` identifies one `RegionSetOwner` lifetime;
- `TermScopeEpoch` identifies one projection, collection, or publication
  scope; and
- `AttachmentGeneration` belongs to one slot and advances only on reuse.

No clock substitutes for another. Exhaustion terminalizes the owner, refuses a
new scope, or retires the slot permanently. The global epoch in the generic
manifest proof is not a production replacement for these clocks.

The owner and its stable blocks may be `Send + !Sync`; they are not running
access. `TermScope`, `TermRef`, resident builders, publication guards, the
exclusive RegionSet execution or collection authority, and C3's future
`RunLease` remain `!Send + !Sync`. A later resident owner may become `Send`
only through a consuming quiescence transition that publishes every root and
continuation, ends every scope and lease, and removes or pins thread-affine
fibers, yielding BIF continuations, ports, and active native attachments. The
destination consumes that sealed core before minting new local access. This is
a C3 contract dependency, not a claim that C3 resident integration exists.

Ordinary process projection tests the low tag, validates the candidate against
the owner scope, and derives its local pointer from a fixed live process space.
It does not discover provenance from arbitrary address ranges or consult a
VM-global table. It proves range, alignment, exact object start, and boxed or
cons shape in owner-local O(1) work. It performs zero attachment-page or
VM-domain work and no lookup, lock, reference count, allocation, atomic
operation, counter update, or VM-count-dependent branch. Observability remains
off this hot path. An external reference resolves only after its tag selects
the cold attachment path, where all three relevant typed authorities are
validated before the offset is used.

The VM identity runtime-owner group claims one `TermDomainState` exactly once,
and one shared scheduler `Environment` owns it: open, closing, and terminal
publication state, nonwrapping generation coordination, publication guard
accounting with sticky exact or inconclusive precision, and terminal-state
coordination. Each scheduler holds one
non-cloneable term-domain lease. `TermDomainState` never owns, discovers, or
projects process RegionSets. Closing nonblockingly seals new lease, target,
epoch, and `TermPublicationGuard` admission. A guard borrows its scheduler
lease, so safe Rust prevents that lease from retiring first. Each scheduler
drains and drops its guards, scheduler-owned `ProcessHeap` values, their
`RegionSetOwner` values, and its other local term stores before releasing the
lease. Releasing the final term lease closes and terminalizes the term domain
exactly once. Only afterward may the runtime owner terminalize VM identity.
Retained projections can read the final identity snapshot, but no publication
or identity mutation can reopen.

### Temporary owner-level family descriptors

The execution word is non-owning immediately. The first vertical retains an
unmigrated family only through `owner-descriptor-v1`, outside process and
Fragment word storage. Each descriptor is owned by a `RegionSetOwner`, Fragment
manifest, or exact literal owner and names:

- one exact physical family;
- its concrete owner and nonzero generation;
- projection, copy, transfer, and scanner obligations;
- every mutable execution-word interior, when the representation has one;
- every external lease retained by the family; and
- the evidence and code deletion that retire the descriptor.

An `ExecutionWord` edge to an unmigrated family uses an external owner slot
whose entry retains that typed descriptor. A Fragment edge records the
descriptor and its lease in the exact manifest. There is no untagged pointer
from a migrated object into a legacy allocation and no old owning value hidden
inside a descriptor.

Resident and immutable descriptors use different owning child-storage types:

```text
ResidentChildren { slots: Box<[ExecutionWord]> }
ImmutableChildren::Fragment { segment, first_word, len }
ImmutableChildren::Literal { generation, segment, first_word, len }
```

`ResidentChildren` belongs to the `RegionSetOwner` descriptor registry and owns
inert words. Its storage is movable, but its exact mutable scanner is available
only through the thread-bound RegionSet execution or collection authority and
yields each slot once. `ImmutableChildren` contains no `ExecutionWord` and is
`Send + Sync` when the exact Fragment or literal capability is. Its ranges are
co-located in that recorded owner; object starts, bounds, and shape are
validated at seal or literal publication. A range cannot refer to a different
owner, recover an owner from a global registry, or survive owner retirement.
Process collection never rewrites those ranges.

A family may have separate resident and immutable descriptor structs or a
private descriptor generic over the child-owner type. No owning enum may join
the two and accidentally attach resident mutation authority to immutable
owners. A borrowed read-only projection view may unify them. Neither owner
admits `Term`,
`OffHeapTerm`, an untyped payload, or a direct process pointer.

The fun descriptor stores metadata and typed identity and code leases; its
children are environment words in order. The flat-map descriptor stores pair
count and ordering metadata; its children are alternating keys and values in
pair order. The native-record descriptor stores record metadata and field
names; its children are values in definition order. These family-specific
layouts are the scanner contract, not conventions interpreted by a generic
payload visitor.

Every field in a migrated cons or tuple can contain any BEAM term, so every
deferred family must have its descriptor before the first constructor changes.
A descriptor with mutable execution-word interiors exposes them to the exact
scanner. An immutable interior may contain only owner-relative values.

#### Persistent map store

HAMT maps use the detached-only exception to these child-owner forms.
`HamtDescriptor` owns one `Arc<PersistentMapStore>` and exposes no mutable
process word slots. It presents an immutable HAMT interface under a
`PersistentMapScope`; node layout, fanout, routing-hash width and seed, and
allocation strategy remain private and reversible. `PersistentKey` and
`PersistentValue` entries contain only these roots:

```text
PersistentRoot::Inline(PortableImmediate)
PersistentRoot::FragmentRoot {
    backing: Arc<SealedFragmentBacking>,
    root: RootId,
}
```

Only portable small integers, atoms, and nil use `Inline`; the interpreter
non-value and every compound or boxed value use a Fragment root. A
`PersistentKey` and its independently replaceable `PersistentValue` cannot
share one Fragment backing: retaining the key after an update must not retain
the old value graph or its manifest. A multi-root Fragment is permitted only
within one semantic lifetime unit, such as one compound key graph or one
compound value graph whose roots retire together. Sharing across independently
replaceable entries requires a later selected partitioned backing and manifest
whose partitions retire independently. The scope supplies the exact VM
semantic domain and sealed owners and permits typed projection failure. Store
nodes contain roots, routing hashes, and positions, never `Term`,
`OffHeapTerm`, `ExecutionWord`, or a process borrow.

One iterative representation-neutral semantic kernel projects current `Term`,
scoped execution values, and persistent roots. `exact map-key equality` is its
named key operation and always means `=:=`. Numeric types remain distinct,
positive and negative float zero remain distinct by bits, compound keys recurse
exactly, and nonfinite floats fail store admission. Nested map equality, hash,
and ordering do not depend on flat-map versus HAMT representation or insertion
order. Valid DAG sharing remains valid; malformed cycles are rejected.

The internal routing hash is local to the VM or store. Exact-equal keys hash
equally, numeric type and signed-zero bits participate, nested map hashing is
representation-independent, collisions exact-compare, and cross-VM rebuilding
recomputes it. It need not match OTP's private HAMT hash and is never exposed
as `phash` or `phash2`; those public algorithms reuse the
`TermSource` projection from `erly-term-hash` over the same semantic kernel.

Observable term ordering ignores routing hashes, roots, Fragment identity,
HAMT paths, and atom indexes. Atoms compare lexically. Maps compare first by
size, then by the complete key sequence in exact term order, then by
corresponding values under the requested comparison mode, matching
`erts_cmp_compound` in the pinned OTP `utils.c`. Flat-map key-index order
remains physical only.

Lookup, membership, remove, and update probing use borrowed scoped keys and
allocate no Fragment. Identity is only a fast path. An existing-key put retains
the stored key root and converts only the new value. An absent-key put converts
key and value into independently retireable backings, acquires every lease,
computes the routing hash, and builds the candidate path before atomic
publication. `update_existing` raises the OTP `badkey` exception without
publication when absent. Source maps and `from_list`
make the last exact duplicate win, merge makes the right-hand value win, and
ETF rejects an exact duplicate.

Default `keys`, `values`, `to_list`, and iterator order is unspecified. The
default iterator holds a bounded path cursor rather than an O(n) snapshot.
Ordered or custom iteration and deterministic ETF may materialize an order at
the caller, but persistent schedules and caches retain only roots or positions.
An order cache is allowed only when every key remains order-stable for that
owner lifetime; lifecycle-sensitive identity keys evaluate current order
through the scope. Reading a compound key or value attaches it through the
caller's `TermBuilder`.

Same-domain transfer can retain root handles. Cross-VM transfer rebuilds roots
through the destination factory, reclassifies identities, reacquires leases,
recomputes routing hashes and observable ordering, and rejects keys that
collapse under destination exact map-key equality before publication. The
bridge is rejected if it requires a whole-map Fragment rebuild for every
update, forbids nested maps, or retains a direct process pointer.

Owner clone, drop, copy, and external-lease work may continue inside a deferred
descriptor and is counted per family. Ordinary execution-word clone and drop
never dispatch to that work. V1a admits no legacy cons or tuple descriptor;
each later family migration deletes its descriptor and counters in the same
family series.

### Process heap and collector

The process heap stores cons cells and variable-sized headered objects in
contiguous word blocks. A header defines object kind, size, and which following
words are term slots. External payload descriptors are shallow heap objects;
their separately owned bytes, resource state, or exact identity storage do not
move with the descriptor.

Each occupied `RegionSetOwner` attachment slot is one closed payload equivalent
to `RegionAttachment::{Fragment, Literal, Deferred}`. It atomically owns the
selected backing or descriptor, its exact
`ExternalManifest<ExternalLease>`, and one move-only `RootGroup`. Opaque
`RootId` values are scoped to that group. Every group root names the same
backing slot and retirement unit; groups cannot span backings or split
retirement. Storage, roots, and manifest authority are never published or
retired through parallel tables.

A cold `TermPublicationGuard` spans candidate admission and slot publication.
It exists only while the shared VM term domain is open and the exact owner
generation and scope epoch remain live. It owns rollback of an unpublished
candidate. While the slot is closed, successful publication selects a fresh
nonzero attachment generation, or advances it for reuse, then atomically
installs that generation, the owner kind and bounds, backing, manifest, and
`RootGroup`. Only after the complete slot is visible may it mint the attached
handle. Guard release after linearization is nonpanicking. Normal telemetry
remains exactly conserving; impossible release underflow, overflow, corrupt
state, or control-lock poison makes precision sticky inconclusive and cannot
narrow authority. Direct process projection never acquires this guard.

The safe backend must implement the same owner-local O(1) validation as every
later backend: range, alignment, exact object start, and boxed or cons kind.
Canonical headers can self-identify boxed starts, while a compact side index
can identify cons starts. A bitmap, byte table, interval directory, or another
encoding is not selected here. The density packet reports its capacity,
retained bytes, and lookup work, and the implementation may change without
changing execution words or public projection.

The collector is generational and compacting:

- a minor collection evacuates live young objects and rewrites every affected
  root and interior edge;
- a major collection compacts all movable process-heap generations;
- forwarding state is confined to from-space while the process is stopped;
- old-to-young mutations pass through a write barrier, whose remembered-set
  representation is selected with production counters;
- attached fragments and exact literals are immutable spaces and are not
  rewritten by ordinary process collection; and
- attachment retirement cannot occur while a live process word names that
  owner slot.

Retirement and reuse remain unavailable until one major or explicit full trace
covers every typed root, reachable process interior, resident descriptor child,
attached handle, manifest, and native statepoint and then yields typed
quiescence. A minor trace cannot establish slot reuse. Per-slot attachment
generation advances only on reuse and never wraps.

Heap blocks follow logical process demand. A process must not allocate a 64 KiB
region merely because it constructs one cons cell. The initial allocation,
growth table, old-generation creation, and shrink policy are measured against
the 233-word OTP floor and real DREAM workloads. This is not a requirement to
copy OTP's exact allocator or growth table. It is a requirement that physical
capacity remain explainable by live and requested process storage.

Moving collection is selected even though exact pause tails remain unmeasured
for boxed objects. It is the only retained arm that combines direct hot-path
addresses, bulk reclamation, and bounded fragmentation without imposing stable
object ownership on every heap value. The first production vertical supplies
the missing pause, locality, and density evidence. It can reopen the selection
under the stop conditions below, but it does not require another detached
shadow tournament first.

### Fragment ownership and construction

`fragment-v1` owns a self-contained term graph plus:

- one or more flat word segments using `fragment-word-v1` and
  `object-header-v1`;
- one nonempty move-only `RootGroup` whose opaque `RootId` values resolve to
  exact segment, word-offset, and boxed-or-cons locations in one backing;
- one `external-manifest-v1`;
- an exact VM identity domain and nonzero owner generation; and
- lifecycle state that makes transfer, attachment, integration, and retirement
  consuming operations.

Fragment edges use local segment and word offsets and may target only the same
backing or external payloads named in its manifest. They may not target a
sender heap, receiver heap, unrelated Fragment, or unpinned literal generation.
A process heap may target an attached Fragment through its `RegionSetOwner`
slot;
the Fragment never embeds that process-local slot.

The initial `CompactTupleConsBackingV1` limits its private directory to segment
indices `0..=511`, each with local word offsets `0..=2^24 - 1`. Packing a
coordinate as `(segment_index << 24) | local_word_offset` gives adjacent,
nonoverlapping intervals across all 512 segments, exactly `2^33` words, and a
maximum packed coordinate of exactly `2^33 - 1`. Pinned OTP 29.0.5 limits tuple
arity to `(1 << 24) - 1`; one tuple header makes the largest tuple exactly one
stride. This proves the compact tuple and cons backing only, not a universal
Fragment, segment, binary, or large-object limit. Every production
`SealedFragmentSegment` retains its compact O(1) exact-start and shape index.
The first backing uses two packed bits per tuple-and-cons word as the
correctness baseline. It enforces this section's 512-segment and `2^24`-word
external coordinate envelope while moving the original word allocations and
root table from the structural proof. Sparse, paged, and hybrid alternatives
remain private later measurements for full and tiny segments.

Every initialized local object is reachable from the exported-root union. A
Fragment may preserve arbitrary DAG sharing, including descendants shared
between roots, but it never publishes a local cycle. Unused allocation capacity
outside published segment extents is retention slack only when no initialized
word or object remains there. An initialized object not reached by a root is
malformed storage rather than slack.

The version 1 lifecycle is consuming:

| Owning state | Successful consuming successor | Consuming terminal |
| --- | --- | --- |
| `Building` | `SealedUnique` | `Retired` on abort, panic, allocation failure, or seal rejection |
| `SealedUnique` | `InTransit` or `SharedImmutable` | `Retired` when the unique owner is cancelled or dropped |
| `InTransit` | `AttachedUnique` | `Retired` on rejected transfer, receiver exit, stale destination, or cancellation |
| `SharedImmutable` | `AttachedShared` | `Retired` when the final shared owner is released |
| `AttachedUnique` | `Integrated` | `Retired` when retained attachment ownership ends |
| `Integrated` | None | `Retired` after its consuming partition is installed |
| `AttachedShared` | None | `Retired` when the final attachment and shared owner are released |

`Retired` is terminal. Each transition consumes its input owner, so failure
cannot roll back to an earlier state and release the same manifest twice.

The unique states name the whole owner. After sharing, `SharedImmutable` and
`AttachedShared` name individual capabilities over one immutable backing; a
capability may be consumed while other shared capabilities remain. Only the
final capability retires the backing and its manifest.

Sharing is explicit and irreversible for that owner. `AttachedShared` cannot
integrate or expose mutable segment adoption. Attachment installs an exact
closed slot whose selected or advanced per-slot generation, owner kind, bounds,
complete `RootGroup`, backing, and manifest are published atomically in the
receiver's `RegionSetOwner` without rewriting the immutable backing. A
`TermPublicationGuard` closes the admission-to-publication interval, and the
attached handle is minted only after the complete slot is visible. The same
backing can attach under different slots in different processes. First
projection validates the slot and produces an owner-qualified projected locus
containing the backing and segment origin. Nested edges resolve through that
backing's local segment directory and retained exact-start index, with no
process-global or VM-global registry lookup. A unique attachment may:

- remain attached when retained slack is within policy;
- adopt a self-contained segment without copying; or
- copy the exact live subgraph into the process heap and retire the remainder.

Known-size builders reserve an exact flat owner and publish valid headers only
after every field and manifest entry is initialized. Unknown-size one-pass
builders use segment-relative references so growing the segment list does not
rewrite prior words. Sealing rejects process-direct values, interpreter
non-values, transient control states, foreign segments, bounds errors, and
wrong object shapes. It also rejects empty root tables, raw or synthetic root
words, initialized orphan objects, local cycles, and any object kind without an
exact immutable scanner. The first structural candidate admits only cons and
tuple objects and performs zero seal copies or swizzles. An input that cannot
size or remain segment-relative needs a separately measured pre-seal builder
normalization pass before it can become that candidate. Such a pass cannot be
hidden in structural-seal work or publication. Attachment itself is always
zero-copy.

Direct receiver construction is allowed only when a consuming builder owns
fresh, unpublished, non-aliased data. An ordinary send whose sender retains the
term copies once into a fragment. It never publishes sender-heap addresses to
the receiver.

Each manifest entry identifies one descriptor edge by segment and word offset,
its exact payload kind and concrete owner generation, and one typed lease
carrier. The version 1 kinds cover binary, resource, magic payload, exact
literal generation, identity or external-node lease, and typed deferred-family
lease. No carrier stores `Term` or `OffHeapTerm`. Seal proves that descriptors
and entries correspond exactly. Every
consuming partition preserves
`acquired = transferred + released` per kind and generation.

One manifest lineage survives every owner state. Retiring `Building` drains
only the entries acquired before construction failed. Retiring
`SealedUnique` or `InTransit` releases every entry not already transferred. A
non-final shared drop changes only shared-owner authority; the final
`SharedImmutable` or `AttachedShared` owner releases the manifest exactly once.

### Public Rust and BEAM interop

The public Rust surface preserves the useful distinction already visible in
the SDK:

- `TermScope<'call>` carries one `VmTermContext`, validated process,
  Fragment, and literal authorities, and an invariant call brand;
- `TermRef<'call>` is a copyable, non-`Send`, non-`Sync` opaque projected
  handle whose private locus is either a resident `ExecutionWord` or an
  immutable Fragment or literal word with its borrowed projection origin;
- `BifArgs<'call>` may retain one resident `&[ExecutionWord]` plus the scope
  and produce handles lazily, so ordinary dispatch does not expand every
  argument into a wider public handle;
- structural projections borrow through that handle and cannot outlive it;
- `TermBuilder<'call>` allocates through an explicit `NativeCall<'call>` and
  its process or call-Fragment authority, never ambient thread-local storage;
- `OwnedTerm` is exactly `Inline(PortableImmediate)` or
  `FragmentRoot(SharedSealedFragment, RootId)` and may cross threads; and
- async, dirty, suspended, and cross-VM work accepts owned terms or resources,
  not process-heap handles.

`ExecutionWord` and `ObjectStorageWord` remain private, exactly eight bytes,
`Copy`, no-drop, inert, and `Send + Sync`. Those auto traits grant no usable
term access. `TermScope`, `TermRef`, resident builders, `BifArgs`, and the
execution or collection authority remain `!Send + !Sync`. The projected-locus
layout is not public ABI. It retains the exact backing and segment or literal
origin needed for nested immutable projection and never recovers that owner
globally. `PortableImmediate` admits only small integers, atoms, and nil, never
the interpreter non-value. Every compound or boxed public owner is
Fragment-backed; an external resource reachable from it is retained through
the Fragment manifest.

The conceptual BIF callback is higher ranked over the call brand:

```text
for<'call> fn(&mut NativeCall<'call>, BifArgs<'call>)
    -> NativeOutcome<'call>
```

Synchronous return and exception values are installed before that brand ends.
Borrowing an `OwnedTerm` creates a scoped `TermRef`; converting a borrowed
value builds a Fragment; cloning an owner explicitly shares an immutable
Fragment. The old `from_raw`, `into_raw`, `from_off_heap`, and `into_off_heap`
seams are deleted. Scoped copy, borrow, `TermBuilder::install_owned`, and
`TermBuilder::attach_owned` replace them. Cross-VM conversion uses the
destination factory rather than reinterpreting the backing.

A call with no live structural borrow may allocate directly in the process
heap through rewritable root slots. When a structural borrow is live, the call
scope freezes movement of that process heap. Further allocation goes to a call
fragment. A collection request becomes pending, not silently ignored. At call
completion the runtime publishes or integrates returned roots, ends every
borrow, thaws movement, and performs a pending collection before BEAM execution
continues when required.

This freeze does not block the scheduler globally. It is bounded by the
synchronous call that already owns the process's exclusive execution
authority. C3 represents that authority with `RunLease`; V1a uses the temporary
mint defined above. A call that can suspend or move to another thread must
convert its arguments to `OwnedTerm` or resources before suspension.

Dynamic reentry must validate VM identity, PID generation, directory
generation, and owner epoch before it can reacquire a process context. A raw
pointer, PID alone, or scheduler-local address is not a reentry capability.

BEAM code observes normal term equality, ordering, hashing, formatting,
serialization, mailbox ordering, and exception semantics. Rust code observes
idiomatic borrowing and ownership. Neither surface exposes whether a value is
currently in young space, old space, a fragment, or a literal generation.

### Signal publication and resident mailbox storage

V1a gives every term-bearing signal field one move-only carrier before queue
publication:

```text
DetachedTerm::Inline(PortableImmediate)
DetachedTerm::UniqueFragmentRoot(SealedUniqueFragment, RootId)
```

Compound and boxed values always use the second arm. Sharing is a separate
consuming operation that produces a `SharedFragmentRoot`; it is never an
implicit clone. The carrier conversion is one exhaustive type change across
`Signal`, `StagedSignal`, `StagedEntry`, `StagedToken`, `CrossSchedSignal`, and
reply-cell types. It covers message and alias payloads, exit and down reasons,
system-task ids, sequential-trace labels, introspection results, dictionary
keys and values, request values, and every current cross-scheduler
`OffHeapTerm`. Identity-only pid, port, reference, and atom fields stay typed
as identities.

The existing single `InboxProducer` ordered queue remains the publication
spine. A queued signal owns each detached carrier until it is drained or
retired. Resident mailbox storage is exactly `Heap(ExecutionWord)` or
`AttachedFragment(AttachedFragmentRoot)`. The first arm is a mutable
`RootInventory` slot; the second is immutable storage retained by the
receiver's `RegionSetOwner`. No Boolean, raw term, or parallel Fragment queue
may reconstruct this ownership distinction later. Slice 5b converts this
schema atomically, but its receiver `TermBuilder` always copies into the heap
arm. Runtime and public code cannot mint or use `AttachedFragment` in 5b.
Slice 5c supplies the complete major or explicit full trace, typed quiescence,
receiver-exit cleanup, retirement and reuse, and density evidence before it
opens public and inbox zero-copy attachment.

Parked fiber completions are process boundary holders and cross in V1a too.
`FiberPark::MultiCall` stores accumulated replies and server-down reasons as
move-only `DetachedTerm` values. Re-parking moves the whole gather; normal or
timeout completion consumes its carriers through the process resume builder,
while interruption, cancellation, process exit, replacement, or drop retires
every unconsumed carrier exactly once. `FiberDeliver::EvalReturn` stores an
`OwnedTerm`. `FiberDeliver::EvalRaised` stores its reason and stacktrace as
`OwnedTerm` values with the typed exception class. The next fiber poll consumes
the completion; cancellation, process exit, replacement, failed installation,
or drop releases its owned roots exactly once. No one-slot or multi-slot fiber
holder retains `OffHeapTerm`, an execution word, or a process borrow.

Unique publication with heap-copy installation is the 5b policy. Slice 5c
opens attachment retention after its tracing, quiescence, receiver-exit,
retirement, reuse, and density proofs pass. C2 may select explicit sharing,
integration, adoption, and placement from counters. C2 also reuses the V1a
carrier and completion laws for the remaining durable boundaries: spawn,
timers, distribution, ETS, persistent terms, native inboxes, sockets,
resource-retained state, term-valued VM settings, and other inventory-named
owners. Process messages, signals, cross-scheduler records, trap/native
completion, and the fiber fields above are already V1a and cannot be deferred
to C2. V1a completes only after the 5c attachment authority join.

### Suspension completion and resident continuation state

The selected trap future is `Send` and yields only:

```text
TrapCompletion::Owned(Result<OwnedTerm, OwnedException>)
TrapCompletion::Resume(Box<dyn ResumeRecipe + Send>)
```

`OwnedException` uses `OwnedTerm` for every term field. A `ResumeRecipe` owns
typed `Send + 'static` plain data and may retain exact detached resources. It
consumes itself under a `ResumeContext<'_>`, constructs through that context's
`TermBuilder`, and returns only a `Returned` or `Raised` disposition after
destination installation. It cannot return or retain an `ExecutionWord` or
`TermRef`. This preserves two efficient producer shapes: build a complete
owned graph, or publish typed data and exact detached resources and construct
the result on the scheduler.

Producer adapters require every capture and builder to be `Send + 'static`.
Scoped handles, resident builders, and running authorities are `!Send`, so a
usable process capture fails to compile rather than becoming an opaque
zero-root promise. The private execution word can move only as inert bits; no
producer, completion, or resume interface accepts it, and it cannot be
projected without the missing authority. The central native-trap and generated
dirty paths convert before manual producers, and the old raw trap constructors
disappear from the migration build in the same series. Traps remain available
throughout the migration.

The process `MailboxAwait` state owns one move-only `MailboxResumeRecipe` while
parked, beside identities, deadline, cleanup authority, and scan state. The
recipe contains no raw `ExecutionWord` or `TermRef`, but may own typed
`Send + 'static` plain data and exact detached resources. It remains zero only
for mutable process-word roots; zero-root does not mean scalar-only or
ownership-free.

Wake first takes the complete await state. Match, timeout, or interruption then
consumes the recipe exactly once with `Message(TermRef<'_>)`, `TimedOut`, or
`Interrupted` under `ResumeContext<'_>`. A successful destination install is
the builder commit point. Construction failure, panic containment, or install
failure rolls back unpublished builder allocations and releases every acquired
or untransferred detached lease exactly once. Cancellation and process exit
take and drop the recipe without invoking it. Await installation failure
consumes and retires the candidate recipe exactly once, returns a typed failure
without the recipe, and leaves no parked owner. Timer, monitor, message,
recipe, and builder ownership therefore
reach one terminal; no wake can later reuse the taken state. Raw and
state-returning built-ins use this builder path, and mailbox await itself is not
disabled.

`YieldingBifContinuation` and `DeferredMessageBuilder` remain process-owned,
non-`Send` resident state. Their term-bearing fields become exact
`ExecutionWord` slots with immutable declared counts and one complete mutable
enumeration through `RootInventory`. They are not converted to Fragments and
are not hidden behind an opaque root exemption.

## Safety feature and migration control

Direct process addresses require an audited unsafe dereference somewhere in
the Rust implementation. ADR 0013 governs the current tagged owner's audited
tagging and provenance kernel. ADR 0041 governs the replacement word and
requires the production kernel to preserve strict-provenance pointer recovery
without restoring owner behavior. The representation remains canonical rather
than a permanent feature-selected public type.

ADR 0009 separately governs swappable unsafe allocation and collection
algorithms. A credible reference backend can keep the selected flat headered
objects in `ProcessHeap`-owned stable `Box<[u64]>` allocations or safe chunks.
The canonical tag kernel exposes them through the same direct word. A copying
reference collector may allocate safe to-space owners, rewrite through safe
term accessors, and drop its old owner set. It is slower and less dense than a
bump region, but it neither restores per-`Term` ownership nor changes the word,
public API, roots, or manifest semantics.

The temporary representation A/B variant is mutually exclusive with the
current `dreamvm-gc/unsafe-arena` implementation at first. Cargo feature checks
must fail the build if both old heap authorities are selected. The new variant
first uses the safe object-owner backend. The migration then replaces the
implementation behind the existing `unsafe-arena` feature with the selected
flat-region allocator and compacting collector. It does not introduce a second
unsafe heap feature, and no build ever has two active process-heap authorities.

The current `unsafe-arena` implementation remains useful evidence, but its
fixed slabs, thread-local allocator, stable box ledger, and bit-48 ownership
flag are not retained. Reusing the feature name does not retain those
mechanisms.

Feature off initially builds the old owning runtime as a temporary control.
Feature on changes the complete interpreter execution-storage slice atomically;
it never mixes an owning `Term` slot with an `ExecutionWord` slot in one
process. Once the word, root, and manifest contract passes the vertical, the
new cons and tuple tags become unconditional and their representation feature
plus old implementations are deleted. Owner-level descriptors remain only for
families not yet migrated. After that flip, both collector builds have one
identical word encoding and public API:

- the safe build uses `ProcessHeap`-owned stable objects or safe chunks as the
  reference collection algorithm; and
- `unsafe-arena` swaps only allocation and collection mechanics after its ADR
  0009 measurement gate.

The fully relative tournament arm may remain test-only for rewrite diagnosis.
It is not a supported runtime representation. A permanent old owning-word
control, per-process representation switch, or mixed-tag implementation for a
migrated family is not an accepted outcome.

## Breaking circular prerequisites

The earlier work correctly prevented premature integration, but several open
items no longer need to block each other.

### Representation before final tuning

Select the semantic word and owner contract now. Prove the exact tag and header
encoding as the first implementation artifact. Heap growth, promotion age,
fragment thresholds, and remembered-set shape are measured behind that fixed
contract. They do not justify multiplying representation arms.

### Heap before a general fragment subsystem

The first vertical owns the minimum exact Fragment path rather than waiting for
a general subsystem. Slice 5b supplies build, seal, unique transfer, heap-copy
installation, and every pre-publication consuming terminal. Slice 5c supplies
attach, retain, receiver-exit cleanup, and attached retirement after its
complete tracing, quiescence, reuse, and density proofs. It supplies the
manifest entries used by migrated lists and tuples, their exact literals,
public `OwnedTerm` and call-fragment values, and every cross-boundary conversion
reached by those families. The version 1 schema also fixes final-owner
retirement for explicit shared capabilities before C2 adopts sharing at durable
subsystem boundaries. The collector initially retains attachments. Sharing
policy, exact integration, segment adoption, and adoption by remaining detached
families follow behind counters. A general optimized Fragment policy is not a
prerequisite for making the process heap real.

### Fragment before every term family

Lists and tuples form the first closed migrated allocation family, but their
fields accept every BEAM term. An external word refers to each owner-level
deferred descriptor, and a Fragment manifest owns each typed deferred-family
or external lease. No deferred owner may point into a new heap unless its exact
descriptor exposes every rewritable interior. Each later family crosses the
boundary once and deletes its descriptor, owner work, scanner, and manifest
bridge arms.

### Interpreter before generated roots

The feature-on vertical disables all JIT and AOT execution, not merely native
opcodes that construct or project lists and tuples. A native function may
receive a migrated value through an argument, literal, helper return, exception,
mailbox result, or call return even when its own opcode family appears unrelated.
Native admission resumes only after RA-6 proves representation-safe arbitrary
inputs, exact statepoint roots, helper paths, exceptions, and returns against
the same root authority. RA-6 therefore gates all native re-enablement, not the
interpreter term and heap proof itself.

### Public borrow before a final NIF implementation

The branded Rustler call arena proves the lifetime shape, and OTP proves the
call-fragment allocation strategy. The first vertical replaces the arena's
owning copied terms with branded root slots and call fragments. It converts the
central call signature, public owned boundary, native-trap seam, and generated
dirty transport together. Family-specific codecs beyond the real V1a fixtures
may follow without reopening the facade or retaining a raw-term escape hatch.

### Architecture trigger before allocator re-profiling

[ADR 0028](../../decisions/0028-term-build-arena.md) deferred flat boxed objects
because allocator pooling addressed its measured workload. ADR 0041 narrows
that decision: its jemalloc and mimalloc selection remains, while the old
allocation-only deferral no longer governs this program. Owning execution
values, stable-box ledgers, graph-shaped messages, generated-code projection,
public roots, and the 64 KiB first slab share one representation ceiling. A
fresh production vertical still measures allocator effects, but repeating the
earlier isolated allocator tournament cannot decide this cross-subsystem
contract.

## First reversible production vertical

The first vertical migrates the complete interpreter execution-storage slice
and the cons and tuple allocation families together. Cons already exercises
moving cells; tuples introduce a variable-sized header and interior term
slots; and nested lists and tuples exercise sharing, roots, messages,
literals, and Rust structural projection. Every arbitrary-term holder changes
with them because any one of those holders can contain either family or an
edge to any deferred family.

That closure includes the minimum `fragment-v1` path. A migrated cons or tuple
cannot fall back to graph-shaped `OffHeapTerm` merely because it reaches a
literal, public-owned, message, thread, scheduler, or VM boundary. V1a builds,
seals, moves, and consumingly retires an exact Fragment at each such boundary.
Slice 5b installs runtime and public values only by copying into the process
heap. Slice 5c opens zero-copy attachment and retention only after complete
trace, typed quiescence, receiver-exit cleanup, retirement, reuse, and density
proofs pass. V1a also converts the entire typed signal and cross-scheduler
carrier plus trap and mailbox-resume completion ownership, because either
boundary could otherwise hide an arbitrary process word. C2 later converts the
remaining detached families and durable subsystems and selects sharing,
integration, adoption, and placement policy.

The vertical is a compile-time build variant. Feature off builds the current
owning-word control. Feature on uses `ExecutionWord` in `ProcessHeap`,
`RootInventory`, interpreter X and Y banks, Y frames, exceptions, process
dictionary, pending runtime state, deferred builders, I/O options, and resident
inbox roots. Deferred families enter through owner-level descriptors. The
slice initially uses the safe `ProcessHeap` object-owner backend. All generated
native execution is disabled. The variant is mutually exclusive with the old
`unsafe-arena` implementation until that implementation is replaced. It does
not branch per process and does not admit a legacy tuple or cons descriptor.

### C1 RegionSet review slices

The RegionSet work is reviewed in five ordered slices. A later slice may be
prepared, but it cannot claim authority before its predecessors land.

1. `Contracts and layout proof` records current layouts, replacement
   arithmetic, compact coordinate bounds, and semantic ownership. It adds no
   production authority and cannot mint `AttachedUnique`.
2. `Compact backing and root identity` introduces
   `CompactTupleConsBackingV1`, production `SealedFragmentSegment` with a
   retained O(1) exact-start and shape index, and opaque `RootId` within one
   move-only `RootGroup`. The entire group uses one backing and one retirement
   unit. This slice still cannot mint `AttachedUnique`.
3. `VM domain and publication ownership` introduces `TermDomainState` in
   `Environment`, non-cloneable scheduler term leases, and the cold
   `TermPublicationGuard`. This slice still cannot mint `AttachedUnique`.
4. `Term-only owner core, append-only attach, projection, and read scan`
   contains one private move-only owner with fixed prototype process spaces and
   lazy paged cold slots. Its guarded path performs every fallible preparation
   before publication, consumes `UniqueAttachmentCandidate` into one boxed
   sole-owner Fragment payload, publishes the complete occupied state, then
   commits the slot cursor and mints a move-only nonowning `AttachedUnique`.
   The still-live guard releases without unwinding; impossible telemetry or
   control-lock poison makes its precision sticky inconclusive rather than
   stranding the publication.
   Borrowed projection and allocation-free immediate tuple-and-cons scan
   revalidate every identity and locus boundary. It includes no process-heap
   embedding, mailbox or public constructor, typed full scan, retirement,
   reuse, or sharing policy. Atomic `ProcessHeap` replacement stays in 5b.
5. `Production scan and reuse convergence` is split again at review. Slice 5a
   first installs the representation-neutral category seal, then binds it to
   owner-qualified `ExecutionWord` slots. Both packets are complete. Slice 5b
   atomically replaces
   `LegacyRootsetAdapter`, safe young and old vectors, old `HeapRegions`,
   parallel manifest storage, every V1a holder and interior, and the resident
   mailbox schema. Runtime and public installation use heap copy throughout
   5b and cannot mint or use `AttachedFragment`. Slice 5c adds the complete
   major or explicit full trace, typed quiescence, receiver-exit cleanup,
   retirement and reuse, and density evidence. Only then does it open public
   and inbox zero-copy attachment. V1a completes only at the end of 5c.

Slices 1 through 4 are
implemented under `term-heap-kernel-migration`. The VM
identity runtime-owner group permits exactly one private domain claim and
returns its first non-cloneable scheduler lease atomically. Primary assembly
moves the unique owner into shared `Environment`; every successfully
constructed sibling acquires one fresh lease. Clones and independently
acquired runtime owners cannot claim another domain. The environment's
VM-wide shutdown authority idempotently and nonblockingly seals new lease,
target, epoch, and guard admission. Scheduler-local drain does not originate
that shared transition. A guard borrows its lease and the exclusive target
witness, is `!Send + !Sync`, and validates a target-owned claim against the
marker's exact weak domain, `RegionOwnerGeneration`, and `TermScopeEpoch`.
Only a lease mints the private marker, and only exclusive mutable marker access
advances its checked, nonwrapping epoch or derives the witness. Each
scheduler's term lease follows all local state in drop order and immediately
precedes identity runtime ownership. The final lease terminalizes exactly once
before final identity ownership retires, and a retained environment or
identity handle cannot reopen the domain. The witness belongs to the Slice 4
owner core, which remains neither process storage nor a production publication
target.

Slice 4 joins that marker with two caller-completed direct-space prototypes
and one cold directory as a single `Send + !Sync`, non-cloneable owner. Stable
boxed word storage and a replaceable dense-byte prototype index provide O(1)
range, alignment, exact-start, and shape validation across the fixed young and
old domains. Validation performs no directory, domain, lock, atomic, reference
count, allocation, counter, or observer work. Empty spaces and an empty cold
directory request zero backing allocations. Page capacity has no default and
is supplied as an explicit nonzero prototype input. Slot and attachment
generation cursors are separate, checked, nonwrapping state machines.

The completed 4b transaction constructs one occupied Fragment state and keeps
the next per-slot generation in that state. Its payload solely owns the sealed
backing, attached manifest, root group, and Fragment identity. Failed
preparation retires the candidate once and advances no slot or generation
clock. Success publishes the complete state before committing its cursor or
returning a capability. The live guard's postpublication release cannot panic.
Normal guard counters remain exact; detected telemetry corruption or mutex
poison is sticky inconclusive and cannot support exact conservation claims.
Private projection validates target receipt, slot,
generation, identity, packed bounds, exact start, and shape before borrowing
the backing. Nested local references stay in that same backing without
RegionSet reentry, global lookup, or weak upgrade. The capability is move-only,
thread-bound, and nonowning; its borrowed projection cannot escape the owner.
The immediate scan supports iterative traversal but is not the typed full scan
assigned to 5a.

Slice 4 cannot alter `ProcessHeap` or mailbox storage, and it supplies no
public construction, retirement, reuse, integration, or sharing authority.
There is no optional or parallel RegionSet sidecar before the atomic 5b
replacement. Its universal Fragment storage adds no language-specific queue or
ownership distinction, preserving one PID and one ordered mailbox for later
integration.

The [focused layout packet](../../perf/experiments/term-region-set-layout.md)
owns the reproducible arithmetic and entry gates. Single-root and tiny backing
measurements must pass before mailbox integration. The physical lazy owner,
post-C3 inline owner, exact-start index, attachment pages, and tiny-fragment
layout remain private measured variants.

### V0: representation and authority proof

Before changing a constructor:

- specify the exact 64-bit tags and headers for every supported architecture;
- specify the distinct sealed Fragment word, local-edge, and transfer law;
- prove the consuming structural seal with nonempty typed roots, complete
  root-union reachability, DAG sharing, cycle rejection, exact object coverage,
  and tuple-or-cons scanner admission before adding Fragment authority;
- prove direct pointer alignment and provenance without reserving bit 48;
- prove external owner-slot and offset ranges against realistic literal and
  attachment counts;
- retain the centralized mutable root inventory and its executable lifecycle
  exclusions as the constructor migration proceeds;
- define consuming external-lease acquire, transfer, partition, and release
  operations;
- define the one-way family migration boundary and one owner-level descriptor,
  projection, copy, scanner, and manifest obligation for every unsupported
  term family;
- reject or detach any shared legacy interior that cannot expose migrated
  pointers for rewriting; and
- enforce that the temporary variant and old `unsafe-arena` cannot select two
  process-heap authorities.

The proof is checked by compile-time layout assertions, property tests for
encode and decode, invalid-word rejection tests, and compile-fail authority
tests. Failure of the bit budget or provenance proof stops implementation.

The exact word and header portion is now implemented by the
[term heap word proof](../../perf/experiments/term-heap-word-proof.md). Its safe
boxed-block backend stores the identical word, derives direct pointers only
from live owner provenance, rejects stale safe process-block tickets and
surrogate external tickets carrying table generation plus global replacement
epoch, and shows by counters that direct projection performs no external-owner
probe. It
proves reuse under explicit caller-supplied complete-scan premises. That word
proof does not implement RegionSet owner generation, scope epoch, or per-slot
attachment generation; the term domain and Slice 4 core now supply those
separate clock seams. The production scheduler now supplies one
`RootInventory`, but the word proof does not yet consume that runtime authority
and is not production authority. It does not change a current `Term`
constructor or runtime path.

The
[Fragment structural seal packet](../../perf/experiments/term-fragment-structural-seal.md)
implements the proof-only consuming candidate, its iterative complexity and
counter contract, and its authority exclusions. Passing that packet does not
create `SealedUnique`, bind a VM or manifest, or authorize a production
carrier.

The
[unique Fragment lifecycle packet](../../perf/experiments/term-fragment-unique-lifecycle.md)
now consumes that proof for the descriptor-free tuple and cons scanner family.
It joins exact VM identity, a VM-wide nonwrapping owner generation, and a real
statically empty external manifest, then implements consuming `Building`,
`SealedUnique`, and `InTransit` ownership. Destination admission validates the
source, Fragment, manifest, and intended destination fields and produces
`UniqueAttachmentCandidate`. That candidate is explicitly pre-install: it
reserves no `RegionSetOwner` slot, grants no projection, and is not
`AttachedUnique`. Slice 4 consumes it under `TermPublicationGuard`, revalidates
the live destination owner generation and scope epoch, prepares the selected
slot generation and complete Fragment payload, publishes one occupied state,
then commits the cursor and mints its private handle. Therefore the public V1a
attachment item remains open even though the focused term-only transaction is
complete.

The feature-gated
[legacy family bridge](../../perf/experiments/term-heap-family-bridge.md)
exhaustively classifies every current physical family, rejects process HAMTs,
and records future binary, resource, magic, identity, literal, and legacy
manifest obligations. Its current owning wrappers are proof inputs only. V0
replaces them with `owner-descriptor-v1` before a family constructor crosses.

### V1a: atomic interpreter list and tuple kernel

The holder and resident-mailbox schema conversion is C1 slice 5b, after the
full-scan adapter in 5a. V1a spans 5b and 5c and completes only after the 5c
authority join. Implement flat cons cells and tuple headers in logical-size
heap blocks. Move
every interpreter and process holder named above to the private execution word
in the same functional slice. Route real constructors, projections, equality,
ordering, hashing, formatting, matching, ETF, copying, and non-native boundary
paths through the new family. Implement heap-only minor, major, and full
relocation with exact root and interior rewrites in 5b; 5c supplies the
complete attachment-aware major or explicit full trace and quiescence proof.

Install the separated resident and immutable descriptor child owners in the
same slice. Fun, flat-map, and native-record descriptors expose their
family-specific ordered children.
`HamtDescriptor` uses the detached-only `PersistentMapStore`, whose keys,
values, routing state, bounded cursors, and ordered materializations contain
only `PersistentRoot` handles or stable positions. No descriptor may use
`Term`, `OffHeapTerm`, an untyped payload, or a raw process pointer, and default
iteration may not retain an O(n) snapshot.

Consume the minimum Fragment authority already proven by slices 2 through 4 in
that same holder conversion: `Building`, `SealedUnique`, `InTransit`,
and heap-copy installation. Slice 4's `AttachedUnique` remains an internal
focused proof; no runtime or public 5b path can mint or use
`AttachedFragment`. The versioned state machine and manifest tests also prove
that the final `SharedImmutable` capability releases the backing manifest
exactly once; general shared-boundary adoption remains C2. Exact literals
containing a migrated list or tuple,
`OwnedTerm` and public-call conversion, process-message publication,
cross-scheduler and cross-thread handoff, and cross-VM transfer must use that
authority and `external-manifest-v1`, then copy into heap storage when the
destination is resident. An unsupported boundary rejects before an
`ExecutionWord` escapes; it cannot route the migrated family through the old
detached graph.

Convert all term-bearing signal, staging, cross-scheduler, token, and reply
records to `DetachedTerm` as one exhaustive change. Drain through
`TermBuilder` into the heap arm of the closed resident mailbox form. Its
`AttachedFragment` arm is present in the 5b schema but remains uninhabited.
Convert `TrapFuture` to owned completion or a `ResumeRecipe`, convert mailbox
wake to
`MailboxResumeRecipe`, and delete their raw-term constructors. Keep yielding
and deferred-builder continuations resident with exact execution-word root
counts and scans. Convert `FiberPark::MultiCall` replies and server-down reasons
to `DetachedTerm`, and convert `FiberDeliver` eval return, reason, and
stacktrace fields to exact owned completion values with the terminal rules
above.

Slice 5c supplies the complete major or explicit full trace, typed quiescence,
receiver-exit cleanup, retirement and reuse, and density evidence. Only after
those proofs pass may runtime and public builders mint `AttachedFragment` or
install the attached resident-mailbox arm. That authority join completes V1a.

All native execution remains disabled in the feature-on build. Opcode-family
filtering is insufficient because arbitrary arguments, literals, helpers,
exceptions, and returns can carry migrated words. Unsupported compound values
cross only through explicit owner descriptors. Counters must show that
execution-word movement and migrated cons or tuple storage perform no
per-object `Rc` or `Arc` allocation, box-ledger insertion, destructor scan,
owner lookup, or family dispatch. Owner operations for each remaining
descriptor are reported separately.

### V2: complete Fragment adoption

Reuse the V1a Fragment authority and carrier from lists, tuples, process
messages, signals, cross-scheduler records, fibers, and suspension completion
at every remaining `OffHeapTerm` holder and frontier: spawn, ETS, persistent
terms, timers, distribution, sockets, native inboxes, resource-retained state,
configuration, and every remaining literal or public-owned family. This C2
work deletes graph-shaped `OffHeapTerm` only after all durable-owner rows in the
holder inventory have crossed. It does not reopen or postpone any V1a process
carrier.

Preserve same-scheduler, cross-scheduler, on-heap, and off-heap mailbox
behavior, selective-receive ordering, and escaped nested subterms. Add shared
immutable ownership, exact integration, segment construction, and adoption
only after root, manifest, retention, and density counters select those
policies. Attachment retention remains the V1a baseline.

### V3: production proof and default decision

Run the proof matrix below with forced collection, real `.beam` fixtures, OTP
differentials, process-density rows, and load-tolerant counters. Compare the
feature-on kernel to the safe control and pinned OTP where the metric is
meaningfully comparable.

Before any default flip, replace the implementation behind `unsafe-arena` with
the new flat-region authority and run a required density and full-collection
packet. It includes 10K-process and 100K-process rows
for empty, immediate-only, one-cons, one-tuple, mailbox-fragment, transient-peak,
and post-shrink states. It records live, retained, reserved, and peak bytes for
minor, major, and full collection, including simultaneous from-space, to-space,
attachments, manifests, and external owners. The packet compares the old
control, the new safe backend, the new arena backend, and pinned OTP where the
host can run the row.

If the vertical clears the gates, record its production status in the
governing ADRs, delete the legacy cons and tuple paths, make their non-owning
tags unconditional, and delete the temporary representation feature in the
same migration series. Other families retain explicit owner descriptors. The
safe object-owner backend remains as the identical-word algorithmic reference;
`unsafe-arena` selects only the measured allocator and collector. If the
vertical hits a stop condition, retain the fixtures and counters, revise the
failed component only, and keep the current production representation until
the revised vertical passes.

### V4: native admission

RA-6 supplies statepoint descriptors and exact root maps for arbitrary live
arguments, literals, helper calls, exceptions, spills, and returns. Only then
does the selected kernel re-enable JIT or AOT execution. Admission is proven
at the VM entry boundary and every side exit; it is never inferred from the
absence of list or tuple opcodes in a function.

## Root, rewrite, and manifest authorities

These are correctness authorities, not interchangeable helper APIs.

### Root authority

One `RootInventory` schema is the sole list of process term holders.
`root-inventory-adapter-v1` consumes a `RootScope` together with a
non-cloneable exclusive execution/collection authority bound to the exact
process identity and heap epoch. It records lifecycle and exact category
counts and presents each mutable `ExecutionWord` slot once to minor
collection, major collection, explicit GC, hibernate, exception unwind, and
later native statepoints. Collectors do not accept an independently assembled
`Vec<&mut Term>` or a mixture of owning and non-owning roots.

The authority is an abstract contract, not a dependency on C3's final resident
shape. C1/V1a mints a compatibility capability only from the current scheduler's
already-exclusive mutable task/process collection boundary. It cannot escape,
cross a thread, or coexist with another mutator. C3 deletes that mint and makes
the production `RunLease` the sole source of the same adapter authority, with
no root-schema change.

Slice 5a is split at the authority boundary, and both packets are implemented.
The generic `RootCategorySeal<Word>` reserves one flat category-major slot
allocation from the immutable plan, consumes one mutable enumeration, retains
one typed bundle for all zero categories, and seals only after every exact
disposition and slot is verified. Process dictionary pairs are demultiplexed
into key and value ranges. Inbox messages and labels share the existing
aggregate O(1) declaration, fill from opposite ends, and preserve category
order with one final label-range reversal. The current `Term` adapter consumes
that same allocation without copying the slot list.

The second 5a packet is implemented under the migration feature. The current
scheduler's exclusive process, task, and heap split mints one fresh invariant
`CompatibilityRootScanGrant<'scan>` only inside an HRTB callback. It is
move-only, `!Send`, and `!Sync`. Its paired
`RegionRootAdmission<'owner, 'scan>` exclusively borrows the exact
`RegionSetOwner` and accepts an `ExecutionWord` only after shallow validation
of the term domain, owner generation, unchanged lexical scope epoch, word
class, and exact direct or external object start. Identity capture does not
advance `TermScopeEpoch`, and admission neither mutates the word nor projects
an interior.

The one-shot `VerifiedRootInventoryV1` owns the verified generic seal, both
authorities, the heap split, and every typed zero proof through the final root
visit. The fresh scan brand prevents escape or lifetime widening. It exposes no
graph trace, completion, quiescence, retirement, or reuse operation. The
production `Term` consumer and `LegacyRootsetAdapter` remain unchanged until
5b atomically converts the heap and holders.

`RootCategory::NativeStatepoint` is versioned with three internal subkinds:
`ActiveStatepoint`, `SuspendedActivation`, and
`ParkedParentContinuation`. Current active and suspended statepoints consume
the existing owner-minted zero proof. A separate interpreter-minted proof
establishes that the current `NativeRecursionContinuation` parked parent
contains no process-heap term words; its module and site `Arc`s and
`Vec<usize>` continuation stack remain detached reconstruction state. The
separate transient `UnwoundFrame` path carries rooted `Vec<Term>` Y frames and
is not covered by the parked-parent zero proof.
V1a cannot construct `Dynamic` in production and rejects it explicitly. A
future term-bearing parked parent may expose only an exact compact
process-owned `ExecutionWord` spill, never a Rust stack, future, TLS, raw native
frame, arbitrary callback, or opaque host scanner. The post-term native slice
opens `Dynamic` through this same adapter under the production `RunLease`, with
the descriptor-selected exact count and one mutable enumeration. Native roots
therefore do not appear by silently changing version 1.

The inventory covers, where live:

- the live X-register extent and live Y-stack slots;
- process dictionary keys and values;
- current exception reason, trace, and caught stacktrace;
- pending apply targets, BIF continuations, and yielding runtime state;
- deferred term builders, pending dictionary writes, and I/O options;
- every on-heap mailbox term and any heap-bearing receive marker or token;
- detached distribution and timer payload ownership boundaries;
- public call root slots and call-fragment result roots;
- attached-fragment root words and owner tickets; and
- later interpreter spills and JIT or AOT statepoint slots.

Identity-only and detached fields that cannot hold a process-heap reference
are classified in the same schema with sealed, owner-minted zero authorities,
not by a second handwritten list. A lifecycle state that makes a root class
impossible carries an executable assertion. The current lifecycle matrix is:

| Scope | X roots | Y roots | Additional interpreter roots |
| --- | --- | --- | --- |
| Running | Selected live extent | Selected live extent | Dictionary, caught stacktrace, exception, pending exception trace, pending apply, yielding BIF |
| `hibernate/0` | X0 exactly | Full retained Y stack | Dictionary, caught stacktrace, pending apply |
| `hibernate/3` | Replacement MFA arity exactly | None | Dictionary and caught stacktrace |
| Taskless | None by type | None by type | None by type; collection also requires proof that no opaque Rust host or native fiber owns the process |

Every scope then adds the shared process roots: the active sequential-trace
label, on-heap inbox message and token slots, deferred builders, pending
dictionary writes, and I/O options. Off-heap inbox fragments, signals,
distribution queues, monitor tags, and timer payloads remain detached and are
classified without traversal. `ProcessImpl`, `Task`, `Pool`, `Process`,
`ProcessFlags`, `ProcessRareState`, `Inbox`, `ProcessTable`, and `TimerWheel`
all use exhaustive patterns without `..`; nested retained record proofs extend
that compile-time tripwire to distribution and timer entries.

An opaque native execution owner is not called root-free. `Resume` exposes an
exhaustive raw-term visitor, but safe Rust cannot enumerate arbitrary user
state inside a Rust host or a suspended coroutine stack. Running and
hibernating collection combines a task split with an outer `ProcessKernel`
proof that both native registries lack that pid. Taskless collection receives
its zero authority from the same owner classification. A resident opaque owner
makes taskless system GC reply `false`; encountering one beside a scheduler
task violates the execution-owner invariant instead of silently omitting its
state. The authority keeps both registries immutably borrowed through
inventory consumption, so this is a temporal absence proof rather than a
zero-sized result of an earlier check. A future type-level detached-capture
contract may replace that refusal.

The current implementation visits borrowed `Term` segments through the generic
category seal, then hands the verified allocation to
`LegacyRootsetAdapter`. V1a replaces only that `Term` consumer with the
versioned word adapter. The arena build checks physical collection pressure
before opening mutable root segments, counting roots, or proving native-owner
absence, so a non-collecting slot performs no registry or root scan. Once
admitted, immutable field lengths and exact provider count contracts reserve the
complete category-major root vector in one allocation. Every mutable provider
is enumerated once. The safe compatibility build uses the
same nonmutating plan because it must predict the snapshots it adds to its
young vector. If GC trace delivery mutates the collecting process, the safe
path refreshes the plan before the single mutable enumeration. The inbox
supplies an exact O(1) on-heap root count packed into its existing
message-count word, which reserves a large default mailbox once without
over-reserving for detached off-heap fragments or growing the hot process
record. Message roots fill that aggregate range from the front and label roots
from the back; one label-range reversal preserves order without a second inbox
scan. Neither path clones term owners merely to describe roots. Typed zero
authorities remain alive beside the slots through collection.

C1 slice 5a establishes the representation-neutral full-scan seal, closed
category dispositions, and its owner-bound `ExecutionWord` admission. Neither
packet claims a complete runtime trace or retirement authority. Slice 5b
consumes the completed adapter for heap-only collection and
holder conversion but cannot attach, retire, or reuse a slot. Slice 5c wires
the complete major or explicit full trace over
every declared root, every reachable direct interior, all resident descriptor
children, attached handles and their `RootGroup` entries, manifest descriptor
edges, and dynamic native statepoints. It produces typed completion for one
stopped owner generation and scope epoch and every visited slot attachment
generation, then combines that completion with consuming quiescence before
retirement or reuse. A minor trace, counter total, or best-effort repository
walk is not sufficient.

### Rewrite authority

Only the collector, holding the versioned exclusive execution/collection
authority, heap mutation authority, and mutable `RootScope`, may install
forwarding state and rewrite execution words. In V1a that authority comes from
the compatibility mint above; after C3 it comes only from `RunLease`. It
rewrites:

- process roots named by the inventory;
- every term slot described by a moved object's header;
- every migrated pointer exposed by a deferred-family descriptor scanner;
- remembered old-to-young edges selected by the write barrier; and
- roots and interior edges copied during unique-fragment integration.

It does not rewrite immutable fragment or literal words during ordinary
process collection. Their owner-relative references remain valid until their
validated owner generation retires. From-space forwarding state is never a
public value and is gone before the exclusive authority is released.

### Manifest authority

`external-manifest-v1` is the sole owner of external binary, resource, magic,
identity or external-node, exact-literal, and typed deferred-family leases
reachable from a Fragment. Each entry identifies one descriptor edge by
segment and word offset, one exact payload family and owner generation, and one
typed carrier that cannot contain `Term` or `OffHeapTerm`.

The production carrier is the closed concrete `ExternalLease` enum with
binary, resource, magic payload, exact literal-generation, identity or
external-node, and typed deferred-family variants. Production owners use
`ExternalManifest<ExternalLease>`. Release is ordinary enum-field `Drop`; the
manifest layer has no release trait object, vtable, callback, or type-erased
release operation. A variant may hold an established typed resource handle,
but its manifest ownership and release path remain statically selected.
Builders record a lease before publishing the header that can expose it.
Sealing proves every external or deferred descriptor has exactly one matching
manifest entry. A Fragment never relies on the clone or drop behavior of a
copied execution word to keep such an edge alive.

Transfer is consuming. Integration partitions manifest entries between live
output and dead remainder, transfers each live lease once, releases each dead
lease once, and retires the source once. Panic, allocation failure, rejected
send, receiver exit, selective-receive escape, and stale-generation failure all
end in the same accounting law:

```text
acquired leases = transferred leases + released leases
```

Debug counters and tests assert that law per payload kind and owner generation.
The execution word never performs lease accounting itself.

## Family migration and deletion seams

Migration proceeds by representation family. A family is complete only when
all constructors, projectors, scanners, copiers, formatters, comparators,
hashers, serializers, messages, literals, and public conversions use the new
contract and the old implementation is deleted.

| Family | New form | Owning bridge and legacy seams deleted after proof |
| --- | --- | --- |
| Cons and `Boxed::Tuple` | Flat process words or flat Fragment words | V1a admits no cons or tuple owner descriptor; delete the process cons slab path, shared-cons ownership flag, tuple owner arm, tuple ledger entries, tuple stable-box visitor, and graph-shaped detached nodes |
| `Boxed::{Float, BigInt}` | Header plus inline scalar or digit words | Delete both family owner descriptors, copy and scanner adapters, and ledger arms after scalar and digit layouts pass forced GC |
| `Boxed::{Pid, Port, Ref}` and the `MagicRef` shell | Fixed header words under ADR 0040 provenance, with future immediates allowed only by a new measured decision | Delete identity owner descriptors while preserving canonical `erly-symbols` projection; identity and magic payload leases remain exact manifest entries where needed |
| `Boxed::{Map, HamtMap}` | Flat-map words in family-ordered descriptor children; detached HAMT descriptor owning `Arc<PersistentMapStore>` with only immediate or Fragment roots | Delete the flat-map descriptor after its header scanner lands; delete shared `Term` keys, values, schedules, default snapshots, and recursive detachment when exact map-key equality, ordering, routing and public hashes, duplicate policies, updates, reads, cursors, nested maps, and cross-VM rebuilding pass |
| `Boxed::{Fun, NativeRecord}` | Headered shell with declared term slots and external descriptors | Delete stable outer owners and collector interior visitors only after every environment or record field participates in the header scanner |
| `Boxed::{Binary, BitBinary, Resource}` and magic payload | Shallow header in heap or Fragment with independent payload in the owner manifest | Delete stable outer owners and per-word ownership flags; retain only payload-level leases and exactly-once finalization |
| `Boxed::MatchContext` | A separately proven unique or pinned cold descriptor | Delete its owner descriptor only after suspension, source-binary, cursor, and collector behavior have a complete lifetime proof |

Slice 5b first removes owning `Term` from every execution holder while family
owners remain behind exact descriptors. After all families and detached
boundaries cross, delete owning `Term::Clone` and `Term::Drop`, ambient
atomic-allocation mode, address-bit owner flags, the boxed-allocation ledger,
stable-box live-address hash sets, graph-shaped `OffHeapTerm`, and unused
snapshot heap vectors. A family adapter that continues growing after its
scheduled deletion point is a stop condition.

The table is also the bridge deletion ledger. A family is not marked migrated
while its old tag can still own a payload or while an old container can hide a
migrated pointer from the scanner.

### V1a boundary deletion gate

The migration build cannot complete V1a until repository and type-level checks
prove all of the following:

- no execution holder, root adapter, resident mailbox slot, descriptor child,
  yielding continuation, or deferred builder stores owning `Term`;
- no descriptor contains `LegacyProcessTerm`, `LegacyDetachedTerm`, `Term`,
  `OffHeapTerm`, `Any`, or a raw process pointer;
- the HAMT store contains no `Term` key, value, routing state, or ordered
  materialization, and default iteration retains no O(n) snapshot;
- `TermRef`, `BifArgs`, and `TermBuilder` have no raw or old-owner conversion
  escape, and construction always receives an explicit scope or destination;
- every signal, staging, token, cross-scheduler, and reply-cell term field uses
  `DetachedTerm`, `Signal::detach_payloads` is deleted, and resident mailboxes
  have neither an ownership Boolean nor a second Fragment queue;
- `FiberPark::MultiCall` replies and server-down reasons use `DetachedTerm`,
  `FiberDeliver` eval return, reason, and stacktrace use exact owned completion
  values, and every completion or drop terminal retires them once;
- trap futures return only `TrapCompletion`, old raw trap and mailbox-result
  constructors are deleted, compile checks reject resident word or handle
  capture, `MailboxAwait` owns exactly one move-only recipe while parked, and
  every recipe terminal conserves detached and builder ownership; and
- every yielding or deferred-builder term field appears in its exact immutable
  count and complete mutable `RootInventory` enumeration.

Remaining `OffHeapTerm` uses must match a C2-owned inventory row. Any use at a
V1a boundary fails the deletion gate even while the type remains for those
later durable subsystems.

## Memory and VM-count consequences

### Process density

Performance is the first priority, but process density constrains the design.
The selected kernel removes several fixed or per-object costs at once:

- one register or root remains one eight-byte word;
- a cons is two adjacent words without an independent owner;
- a tuple is one header plus its element words, not a 48-byte enum allocation;
- unreachable process objects disappear with from-space rather than individual
  owner drops;
- detached lists and tuples share one fragment owner, not one atomic owner per
  node; and
- a process with one cons does not reserve a 64 KiB slab.

The focused 64-bit layout probe asserts the exact current default
`ProcessHeap` and `Process` sizes as 72 and 784 bytes. With `unsafe-arena` they
are 80 and 792 bytes. Replacement arithmetic retains 24 bytes of current heap
policy: one lazy owner handle gives a 32-byte heap and 744-byte process in both
controls; model 48-byte and 64-byte inline owners give 72-byte and 88-byte
heaps and 784-byte and 800-byte processes. These figures prove replacement
cost, not additive sidecar cost. They do not freeze the final owner layout.

Before mailbox integration, measure an empty owner, a single-root backing, a
tiny cons and tuple backing, the first attachment and descriptor pages, and
both resident mailbox arms. Report physical bytes and pointer indirections.
This gate decides lazy and inline placement and tiny backing layout without
weakening the semantic owner contract.

The default-flip packet measures resident-memory slope for stopped processes at
empty, immediate-only, one-cons, one-tuple, shallow-mailbox, and post-peak-shrink
states. It includes 10K and 100K process rows where the host permits them.
Report physical capacity and external manifest bytes separately from logical
live words. Compare current DREAM, the safe new-word backend, the new arena
backend, and pinned OTP; do not infer density from `size_of` alone.

The packet also measures large and nested HAMTs and increasing signal and
mailbox backlog depths. It reports descriptor-registry entries, capacity, and
bytes; resident child words and immutable child ranges; persistent-store HAMT
nodes and bytes; root handles; Fragment backing live, capacity, and retained
bytes; routing state, bounded-cursor, ordered-materialization, and cache bytes;
and `Arc` clone, drop, and strong-owner operations. Shared backing is counted
once physically and again only as a separately labelled logical edge.

Queued accounting separates inline and Fragment-backed `DetachedTerm` entries,
queue capacity, attached roots, attachment-table entries and capacity, retained
Fragment and manifest bytes, and drain or retirement work. Parked accounting
reports resume-recipe count, captured plain-data bytes, detached resources and
bytes, builder acquisitions, transfers, rollbacks, releases, and terminal
consume or drop outcomes. Deep-backlog tests drain, cancel, and kill owners so
retained memory and outstanding leases return to the expected floor.

The physical resident mailbox packet records its measured size, alignment, and
maximum pointer indirections from a queue entry to the usable word or Fragment
root for both `Heap(ExecutionWord)` and
`AttachedFragment(AttachedFragmentRoot)`. The selected direct closed enum is
16 bytes with 8-byte alignment. Its complete common entry is 32 bytes with
8-byte alignment, including the current token and outer message-or-signal
variant, and both arms are inline at zero pointer indirections and zero
placement allocations. Actual `VecDeque` capacity at 10K, 100K, and one
million entries requests the same 32 bytes per slot as the current
`InboxEntry` control. The accepted bounds are therefore 16 bytes for the
resident value, 32 bytes for the complete common entry, and zero indirections
for both arms. The proof-only attached handle is the exact resident nonowning
locator, not a placeholder for later authority fields. It stores one external
word and one nonzero attachment generation. The word carries slot, root offset,
and kind; resolution checks the generation against the current slot before
interpreting that word, while the resident scope supplies the exact owner. The
handle remains unconstructible in production. Rust's safe enum niche is
measured pinned-toolchain evidence rather than a portable ABI promise. See the
[resident mailbox layout packet](../../perf/experiments/term-resident-mailbox-layout.md).

The same packet forces major and explicit full collections after low survival,
high survival, attachment retention, and a transient peak. It reports live and
retained bytes before and after collection, reserved capacity, maximum
simultaneous from-space and to-space bytes, fragment and manifest bytes, and
the post-shrink floor. This accounting is a required default-flip gate even if
allocator and promotion tuning continues afterward.

### One or two VMs

The common embedding case must not pay for hypothetical many-VM support. A
process word carries no VM pointer and does no global VM lookup. The execution
boundary already supplies `VmTermContext`, `RegionSetOwner`, and the exclusive
authority while running; after C3 that authority is `RunLease`. A fragment or
literal lookup touches an attachment slot only after the external tag selects
that path.

### Many VMs

Each VM owns semantic identity tables and literal generations. Each process
owns only attachments it actually uses. Sharing immutable binary bytes or a
resource payload is allowed when its contract is VM-independent, but sharing a
semantic term owner does not merge VM domains.

Cross-VM transfer classifies every local identity. It either reconstructs a
valid destination identity, serializes through the distribution contract, or
returns a typed error. A detached capability carries VM identity, owner
generation, and any required route epochs. It cannot reinterpret source words
under a destination context.

The many-VM benchmark records per-VM fixed bytes, per-process bytes, attachment
bytes, shared external bytes, cross-VM copied words, and context-validation
cost. No many-VM requirement may add a branch, lock, refcount, or table lookup
to ordinary process-local list or tuple projection.

## Measurement counters

Counters are the first line of evidence because they tolerate normal host
load. Every vertical reports at least:

- process words live, allocated, copied, promoted, and reclaimed by generation;
- heap block capacity, slack, growth, shrink, and allocation count;
- root slots visited, rewritten, and rejected as stale;
- object headers scanned and forwarding entries installed;
- write barriers executed and unique remembered edges scanned;
- fragments built, shared, attached, adopted, integrated, and retired;
- fragment words live, capacity, retained slack, copied, and rewritten;
- structural-seal attempts, successes, and one rejection reason; segments and
  roots checked; published words, objects, fields, and local edges validated;
  traversal object entries and edge examinations; shared black edges, gray
  cycle edges, unreachable objects and words; and worklist pushes, pops, and
  peak depth;
- structural-seal object-ledger, color, worklist, and optional adjacency
  lengths, capacities, requested bytes, and aggregate temporary peak, plus
  retained packed-root bytes and segment live, capacity, and slack words;
- structural-seal payload words copied and swizzled, both required to remain
  zero, and consuming candidate cleanup kept separate from later Fragment
  retirement and manifest release;
- manifest leases acquired, transferred, released, and outstanding by kind;
- process-local, detached, and cross-VM graph copies;
- descriptor-registry entries, child words and ranges, capacity bytes, lookup
  steps, and per-family owner operations;
- HAMT store nodes and bytes, persistent root handles, Fragment backing bytes,
  routing, cache, bounded-cursor, and ordered-materialization bytes,
  structural-sharing edges, and `Arc` clone, drop, and strong-owner operations;
- queued inline and Fragment-backed `DetachedTerm` values, queue capacity,
  attachment-table entries and bytes, attached roots, and retained backing and
  manifest bytes;
- resume recipes, captured plain-data and detached-resource bytes, consume and
  drop terminals, builder acquisitions, transfers, rollbacks, and releases;
- per-object owner operations and ledger operations, which must reach zero for
  migrated families;
- call freezes, call-fragment allocations, pending collections, and thaw-time
  integrations; and
- direct process projections versus external attachment resolutions.

Wall-time, cache, TLB, allocator, pause-tail, and resident-memory measurements
follow only after counters show the intended structural change. Quiet-host
baselines are checkpoints, not the inner development loop.

## Proof matrix

Every row runs against both the new build variant and the safe control. Rows
with BEAM-observable behavior also run against the `mise.toml`-pinned OTP using
real `.beam` fixtures.

| Area | Required cases | Proof |
| --- | --- | --- |
| Word encoding | Every process immediate, direct address, external slot, header, forwarding state, maximum offset, stale safe process-block generation, stale surrogate table generation, stale surrogate global replacement epoch, malformed word, and every Fragment immediate, local edge, forbidden process or control state, and malformed segment | V0 layout assertions; `Copy`, no-drop, inert-word `Send + Sync`, movable proof-owner `Send + !Sync`, and proof scope `!Send + !Sync` checks; property round trips; invalid-word rejection; cross-type compile rejection; and Miri where applicable |
| RegionSet layout and clocks | Default and `unsafe-arena` current layouts; lazy replacement; 48-byte and 64-byte inline controls; empty, single-root, and tiny tuple or cons backing; attachment and descriptor pages; independently stale owner generation, scope epoch, and slot attachment generation; independent owner, scope, and slot exhaustion | Slice 4 provides reproducible replacement arithmetic, separate clocks and exhaustion, zero empty backing, direct-path isolation, guarded failure conservation, stale receipt and slot rejection, inhabited Fragment attachment sizes, and checked linear 10K and 100K prototype density. The 128-byte owner remains a nonselected semantic prototype and fails the stricter empty-density gate. Its 24-byte occupied slot points to one 128-byte sole-owner payload; the 56-byte capability is nonowning and the 40-byte projection is borrowed. A two-slot-page one-root fixture requests 265 cold bytes across seven physical allocations, including the Fragment's four retained allocations exactly once. The lifecycle snapshot observes that same Fragment row and is not additive. Guard release is nonpanicking after publication and marks telemetry precision sticky inconclusive on detected corruption or control-lock poison. The resident-mailbox packet selects a 16-byte direct closed value and a 32-byte complete common entry with zero indirections and allocations for both arms, matching the current entry control through a one-million-entry backlog. The placement tournament rejects every safe composition. The joined storage-kernel packet retains the 24-byte exact-domain marker and higher-ranked scope, B4 as a separate 32-byte core plus unified-backing control, and B5 as a 32-byte coallocated leading hypothesis. Both request 40 empty bytes including the handle. The safe planner proves checked semantic coordinate limits, section layouts, and reconstruction; properties prove dense and packed exact-start equivalence and semantic pre-swap conservation. Candidate reports distinguish proved, projected, unproven, and disproved properties. No raw allocation, provenance, deallocation, actual old-address lifetime, allocator residency, or production constructor is proved. No current ADR authorizes that kernel. A coordinated ADR 0041 amendment must explicitly extend ADR 0009's narrow ADR 0013 canonical-kernel exception and reconcile canonical words with separate storage ownership before Miri, property, fault, allocator, density, relocation, projection, and workload admission. No additive sidecar or rare-state, scheduler, or PID-table owner is allowed; physical `ProcessHeap` replacement stays atomic in 5b. |
| List and tuple behavior | Empty, proper, improper, deep, wide, nested, shared subterms, aliases, and cycles where a supported external type permits them | OTP differential for equality, exact equality, ordering, hashing, formatting, matching, and ETF round trips |
| Deferred descriptors | Separate resident and immutable child owners; Fragment and literal ranges; fun environment, flat-map pairs, and native-record fields; malformed bounds and owner generations | Exact slot-count and one-visit tests, immutable-range seal and owner-co-location validation, auto-trait compile tests, registry and child capacity accounting, and compile or repository proof that no descriptor contains `Term`, `OffHeapTerm`, `Any`, or a direct process pointer |
| Persistent HAMT store | Immediate and compound roots, numeric type and signed-zero keys, lexical atom keys, invalid nonfinite floats, nested maps and DAGs, malformed cycles, routing collisions, every duplicate policy, immutable updates, repeated replacement of large values under a retained key, same-domain reuse, returned compound values, and cross-VM key collapse | Exact map-key equality, map comparison, routing and public hashes, unspecified default iteration with a bounded cursor, ordered materialization, node/root/backing/cache/cursor bytes, `Arc` operations, structural sharing, existing-key root retention, independent old-value backing and manifest retirement, destination rebuilding, atomic failure, and no-whole-map-rebuild counters |
| Minor collection | Collection after every allocation point with roots in X, Y, dictionary, mailbox, exception state, and pending runtime state | Forced-GC fixtures plus exact root and rewrite counters |
| Major and full collection | Young and old sharing, dead old objects, old-to-young edges, repeated minors, low and high survival, attachments, transient peak, and post-peak shrink | Forced-GC fixtures, remembered-edge assertions, live, retained, reserved, and simultaneous from-space plus to-space peak accounting, and pause distributions |
| Lifecycle roots | Exception raise and catch, stacktrace, hibernate, yielding BIF, pending apply, deferred builder, dictionary write, I/O options, timer, and distribution state | One root-inventory fixture per state and OTP behavior where observable |
| Mailbox | Same and cross scheduler, on-heap and off-heap mode, sender retains or consumes, selective receive skips and removes, escaped nested subterm, deep backlog, receiver exit, and kill during transfer | 5b ordering differentials, copy counters, a compile or type proof that only the heap arm is constructed, and the measured resident-entry size and indirection bound; 5c retention counters, attachment-table capacity, receiver-exit cleanup, owner-state assertions, and leak checks |
| Signal carrier | Every term-bearing signal, staging, token, cross-scheduler, reply-cell, fiber multi-call, and fiber eval-completion arm; identity-only fields; priority; deep backlog; cancellation; owner death; migration flush | Exhaustive constructor and pattern checks, one producer queue, 5b unique-owner and heap-copy assertions, 5c attachment-retention assertions, terminal conservation, and zero V1a `OffHeapTerm` or ownership-Boolean fields |
| Fragment structural seal | Empty root table; exact and repeated typed roots; boxed and cons shape mismatch; unsorted dense segments; duplicate and missing segment IDs; single and multi-segment graphs; shared diamonds; orphan objects; self, same-segment, and cross-segment cycles; capacity slack; forged payload headers and cons interiors; every unsupported object kind; malformed word, extent, overlap, gap, and edge; and native-stack-depth chains | Consuming success and rejection tests; packed-root layout and cross-type privacy proofs; exact `O(S + W + E + R)` work and temporary-byte counters; exact two-bit retained start-index capacity; O(1) start-kind-first shape validation; report separation; complete root-union visit equality; tuple and cons scanner exclusivity; zero retained temporary metadata; zero payload copies and swizzles; and structural cleanup without Fragment or manifest authority |
| Fragment lifecycle | 5b build, seal, transfer, heap-copy installation, allocation failure, and rejected send; 5c unique zero-copy attach, same backing under different process slots, nested local-directory projection, retain, stale owner, receiver exit, and repeated retirement attempts; later C2 share, integrate, and adopt paths | 5b state-machine, auto-trait, heap-copy-only, and manifest tests; 5c retained segment exact-start and shape index, one-backing `RootGroup`, guarded atomic attachment-generation-plus-kind-plus-bounds-plus-backing-plus-manifest-plus-roots slot assertions, and manifest accounting law; later exact integration root rewrites |
| Attachment retirement and reuse | Full roots, reachable process interiors, descriptor children, attached handles, manifests, native statepoints, receiver exit, stale owner, stale scope, and stale slot generations | 5c typed major or explicit full-trace completion followed by consuming quiescence, receiver-exit cleanup, density evidence, retirement, and reuse; no minor-scan, counter-only, or best-effort reuse proof; nonwrapping exhaustion terminals |
| Literals and code | Nested literal subterms, module reload, old-generation purge, exact generation pin, and stale ticket | Differential behavior, generation assertions, and zero premature release |
| Binaries and resources | Heap binary descriptor, shared bytes, sub-binary, resource and magic payload, success, panic, partial build, integration, and receiver exit | Manifest acquire/transfer/release counters plus destructor-once assertions |
| Rust borrow | Decode borrowed list and tuple, allocate with no borrow, allocate with a structural borrow, return nested subterm, badarg, panic, and collection requested while frozen | Compile-fail lifetime tests, call-fragment counters, thaw-time GC, and no stale projection |
| Async and dirty work | Attempted borrowed escape, owned completion, plain-data or detached-resource resume recipe, dirty thread transfer, cancellation, process exit, result or exception return, mailbox message, timeout, interruption, await install failure, builder failure, and dynamic reentry with stale epochs | Compile-fail rejection of scoped handle and mutation-authority capture, repository proof that no completion interface accepts or projects an inert word, typed runtime rejection, exactly-once recipe and owned-graph retirement, zero process-word-root mailbox await with exact recipe ownership, builder rollback and lease conservation, exact yielding and builder root scans, ownership accounting, and scheduler liveness |
| Cross-VM | Same semantic value in distinct VMs, local PID and reference, literal-backed term, detached term, shared binary, invalid destination, and stale VM identity | Equality and wire differentials, explicit classification, and copy/context counters |
| Native boundary | All generated native execution rejected in the initial build; later arbitrary inputs, literals, helpers, exceptions, returns, live registers, spills, and side exits at every statepoint | VM admission assertions first, then RA-6 root-map verification and interpreter differential |
| Density | Empty, immediate-only, one cons, one tuple, mailbox fragment, large and nested HAMTs, deep signal and mailbox backlogs, resume recipes, many small live objects, large transient peak, and shrink at 10K and 100K processes | PSS slope; descriptor, HAMT, Fragment, attachment, queue, recipe, heap, and manifest counters; accepted mailbox-entry size and indirection bound; old control and safe new-word comparison; new arena comparison; and pinned OTP reference |
| Concurrency | Process migration, scheduler wake, message arrival during suspension, fragment publication, receiver exit, and resource finalization | Loom or deterministic schedule tests where possible, stress tests, and sanitizer runs |

One pinned-OTP fixture must join these rows rather than testing them as isolated
unit shapes. It builds a map above the flat-map limit with nested list and
tuple keys and values, captures the map in a fun, crosses a signal and a
cross-scheduler boundary, forces collection and yield, exercises suspension
and cancellation, performs an ETF round trip, and asserts the exact result.
Add a native-record companion only where the same fixture cannot reach that
descriptor family.

The differential oracle decides behavior, not internal layout. DREAM does not
need to reproduce C BEAM assembly, allocator internals, or exact collection
timing. The structural counters decide whether DREAM's own Rust design removes
the intended work.

## Stop and revision conditions

Stop the vertical and revise the named component if any of these occurs:

- the 64-bit layout requires a non-portable address bit, loses the direct
  process projection path, or cannot represent realistic external owners;
- ordinary list or tuple projection gains a universal lookup, refcount, lock,
  allocation, or VM-count-dependent branch;
- exact roots cannot be centralized, or a lifecycle state needs an untracked
  raw term slot;
- the first list and tuple vertical still performs per-object owner or ledger
  operations after the family claims migration;
- a migrated field or legacy interior can hide a direct process pointer from
  its owner-descriptor scanner or Fragment manifest;
- process PSS slope or minimum physical heap capacity regresses materially
  against the current control without a compensating measured runtime benefit;
- the 10K and 100K density rows or major and full collection retained and peak
  accounting have not completed before the default decision;
- simultaneous from-space, to-space, fragment, and external-owner peak is
  unbounded or violates the explicit memory budget accepted with the packet;
- compacting pause tails or copy volume remain unacceptable after reasonable
  promotion, growth, and remembered-set tuning;
- common borrowed calls are forced to copy whole argument graphs, or a process
  heap freeze can escape the bounded synchronous call;
- fragments retain unbounded slack, leak or double-release a manifest lease,
  or permit a fragment-to-process edge;
- descriptor registries, HAMT nodes, root handles, Fragment backings, caches,
  cursors, ordered materializations, attachment tables, queued detached
  carriers, or resume recipes
  retain unbounded or unaccounted capacity, or shared backing is double-counted;
- the resident mailbox value exceeds its accepted 16-byte bound, the complete
  common entry exceeds 32 bytes, either arm gains a pointer indirection or
  placement allocation, or deep signal/mailbox backlogs and large nested HAMTs
  do not return to their measured retention floor after drain or owner death;
- cross-VM transfer can reinterpret local identities or storage under the wrong
  context;
- the temporary bridge grows beyond its scheduled family or becomes a general
  runtime adapter;
- a build can activate the old and new unsafe heap authorities together, or the
  safe reference backend diverges in word encoding or public semantics;
- generated code needs a helper or state materialization for every ordinary
  projection after statepoints are introduced; or
- making the selected `unsafe-arena` algorithm the default cannot clear ADR
  review and benchmark evidence.

A stop does not automatically select the old design. Preserve the failing real
fixture and counters, identify which contract component failed, and compare the
minimum alternatives against that production case. Reopen moving versus
non-moving only if compacting rewrite or pause costs dominate after policy
tuning, or if the Rust borrow contract cannot be implemented with bounded call
fragments. Do not reopen it merely because a first growth table or promotion
age is poor.

## Blocking facts and migration measurements

The distinction below prevents both premature coding and endless tournament
work.

### Facts that block the first constructor change

- The `region-set-v1` contract and layout proof is frozen without production
  authority. `CompactTupleConsBackingV1`, retained segment exact-start indexes,
  and the complete move-only `RootGroup` are implemented inside the private
  unique Fragment lifecycle. The private term-domain lifetime, typed clocks,
  lease accounting, nonblocking admission seal, exclusive target witness, and
  term-only `RegionSetOwner` are implemented. The owner core has
  two stable direct spaces, an O(1) replaceable start-index prototype, and a
  lazy cold directory that requests no empty backing. Its private guarded
  append-only installer, nonowning capability, borrowed projection, and
  immediate tuple-and-cons scan are complete. It has no public projection or
  `ProcessHeap` embedding. The representation-neutral full-scan seal is
  complete, as is its owner-bound `ExecutionWord` adapter. The joined compact
  storage tournament retains the full-marker higher-ranked authority, a
  separate unified-backing control, and a coallocated leading hypothesis. Its
  safe planner and semantic oracle do not prove the raw kernel. No current ADR
  authorizes it. A coordinated ADR 0041 amendment must explicitly extend ADR
  0009's narrow ADR 0013 canonical-kernel exception and reconcile canonical
  words with separate storage ownership. The audited allocation
  implementation, mandatory admission matrix, and atomic 5b holder conversion
  remain ordered work after that ruling.
- `region-set-v1`, `root-inventory-adapter-v1`, and the safe process-block
  backend have not yet replaced the proof-only owners, the `Term`-based
  `Rootset<'_>`, young and old vectors, old `HeapRegions`, and snapshot
  control.
- The proof-only structural seal is implemented and proves nonempty typed
  roots, dense normalized segment identity, exact object coverage, complete
  reachability, acyclicity, iterative bounded work, temporary-memory
  accounting, and zero payload copying. Its first compact-backing prerequisite
  retains the two-bit O(1) start-kind index while returning the 592-byte report
  separately from runtime backing.
- The first production-owner join now consumes that proof for descriptor-free
  tuple and cons storage through `Building`, `SealedUnique`, `InTransit`, and a
  destination-admitted `UniqueAttachmentCandidate`. It supplies VM-wide owner
  generation uniqueness, an exact empty manifest, compact backing and root
  identity, consuming terminals, and registry-free lifecycle and retained-byte
  accounting. Slice 4 now consumes that candidate, revalidates owner generation
  and scope epoch, publishes one complete sole-owner Fragment slot, and then
  mints private `AttachedUnique`. Production holders, complete typed scan,
  retirement, reuse, and mailbox attachment remain blocking.
- Every deferred family needs a concrete `owner-descriptor-v1`; the current
  `LegacyProcessTerm` and `LegacyDetachedTerm` wrappers are classification
  evidence, not production descriptors. The fun, flat-map, and native-record
  child layouts and detached-only `PersistentMapStore` HAMT bridge must exist
  before arbitrary nested values can cross. Persistent keys and independently
  replaceable values must use independently retireable Fragment backings and
  manifests.
- Concrete binary, resource, magic, identity, literal, and deferred-family
  adapters have not yet joined real descriptor locations, Fragment storage,
  and the consuming manifest nucleus.
- Every arbitrary-term interpreter holder named in the
  [holder inventory](execution-word-holder-inventory.md) must be ready to
  change in the same 5b holder slice.
- The exhaustive `DetachedTerm` signal conversion, closed resident mailbox
  form, owned trap completion, resume-recipe protocol, and zero-root mailbox
  resume contract must replace their raw and procedural boundaries in that
  same 5b slice.
- `FiberPark::MultiCall` replies and server-down reasons and `FiberDeliver` eval
  result, reason, and stacktrace still use `OffHeapTerm`; their detached or
  owned V1a completion terminals are not implemented.
- The temporary build authority already rejects `unsafe-arena` and the legacy
  generated ABI; those fail-closed checks must remain while V1a is active.

These facts require design and proof, not a benchmark between arbitrary heap
variants. If any proof fails, report the failed invariant and design the
smallest alternative that can satisfy it.

### V0 facts now proved

- One typed `RootInventory` now owns running, `hibernate/0`, `hibernate/3`,
  and taskless collection. It links exhaustive storage-owner splits, consumes
  sealed zero-root authorities, and refuses taskless collection when an opaque
  native execution owner remains resident. The focused evidence lives in the
  [collector and root packet](../../perf/experiments/term-collector-root-tournament.md).
- One authoritative feature-gated private `ExecutionWord` fixes every primary
  tag, external slot and offset field, flat header kind, and heap-control
  state. Direct projection derives provenance from an owner-minted block
  scope, all narrower payloads require canonical upper zeros, and arbitrary
  words are classified or rejected without panic. The safe proof backend
  rejects stale safe process-block generations and surrogate external tickets
  using table generation plus one global replacement epoch. It makes the
  caller-supplied complete-scan premise explicit before reuse and records zero
  external probes for direct projection. That word backend does not implement
  independent owner generation, scope epoch, or slot attachment generation.
  The term domain and Slice 4 owner core now supply distinct nonwrapping owner,
  scope, slot, and attachment-generation clocks, their exhaustion proofs, and
  guarded stale attachment rejection.
  `object-header-v1` rejects `0x80..=0x8f`; V0
  retains those codes only as closed owner-descriptor family metadata outside
  word storage. Raw construction and classification remain behind an explicit
  proof facade, and no production holder accepts the word. The proof does not
  consume the production `RootInventory` authority and is not production
  authority. `ExecutionWord` and `ObjectStorageWord` now prove inert
  `Send + Sync`; proof, projection, scan, quiescence, and migration-mutation
  authorities remain `!Send + !Sync`, while the safe backing owners are
  `Send + !Sync`. Production RegionSet binding and holder conversion remain
  open. The focused evidence lives in the
  [term heap word packet](../../perf/experiments/term-heap-word-proof.md).
- The same proof facade now fixes the distinct private
  `FragmentStorageWord` and checked `SegmentId`, `WordOffset`, and `WordCount`
  substrate. Portable immediates and canonical headers reuse the selected bit
  patterns, while local boxed and cons edges use one-based 28-bit segment and
  33-bit offset coordinates. The word rejects every process-direct,
  interpreter non-value, forwarding, uninitialized, free, reserved, and
  noncanonical state. There is no conversion to `ExecutionWord`, and no
  builder, backing, directory, seal, manifest, RegionSet, projection, or GC
  consumer has landed. The focused evidence lives in the
  [term heap word packet](../../perf/experiments/term-heap-word-proof.md).
- The one-way compile-time family boundary classifies ownership and scanner
  obligations for every current physical family. Process HAMTs fail admission
  until detached, all ordinary container slots are exposed, and future
  external leaves retain their exact manifest kinds. Fresh per-callback brands
  prevent an admitted owner from escaping or entering a different heap's
  scope. Its current owning wrappers must be replaced by the separated
  resident and immutable descriptor child owners before production use. The
  focused evidence lives in the
  [legacy family bridge packet](../../perf/experiments/term-heap-family-bridge.md).
- Feature-on VM admission rejects the shared legacy owning-term ABI required by
  every dynamic JIT and retained AOT entry. Safe lowering and AOT object
  inspection remain available. The exact feature matrix and diagnostic checks
  live in the
  [build-authority packet](../../perf/experiments/term-heap-kernel-build-authority.md).

### Facts that block the default flip

- ADR 0041 now amends ADR 0013 and narrows ADR 0028. ADR 0009's algorithmic
  measurement gate has not yet been cleared by the replacement `unsafe-arena`.
- The required 10K and 100K process-density packet has not yet compared the old
  control, safe new-word backend, new arena backend, and pinned OTP.
- Descriptor, persistent HAMT, Fragment backing, cache/cursor, `Arc`, queued
  detached carrier, attachment-table, resume-recipe, large/nested-HAMT, and
  complete drain and post-owner-death accounting is not yet complete. The
  resident-mailbox subpacket has accepted its 16-byte value, 32-byte common
  entry, and zero-indirection bounds, including 10K, 100K, and one-million
  queue-capacity rows; it does not substitute for the remaining owner ledgers.
- Major and full collection do not yet have accepted live, retained, reserved,
  simultaneous-space peak, and post-shrink accounting.
- Safe-versus-arena property tests have not yet proved identical word, root,
  manifest, public API, and BEAM behavior.
- Every old cons and tuple constructor, owner, ledger, copier, and scanner seam
  has not yet been deleted.

RA-6 is not a default-flip prerequisite while generated native execution stays
disabled. It is a hard prerequisite for re-enabling any JIT or AOT entry.

### Facts measured during the vertical

- young-survivor promotion age and major-collection cadence;
- initial heap block size, growth table, old-heap creation, and shrink policy;
- bump-block allocator implementation and size classes;
- card, slot, object, or other remembered-set representation;
- exact-flat sizing-pass cutoff and chunk size;
- fragment retain, adopt, and integrate thresholds;
- inline message and direct receiver-build thresholds;
- root visitor storage and reusable small-table capacity;
- locality, cache, TLB, branch, and allocator effects;
- collection and fragment pause distributions;
- one-VM, two-VM, and many-VM fixed and marginal memory;
- JIT and AOT statepoint layout after interpreter proof; and
- the family order after lists and tuples.

These measurements may change policy and sequence. They do not justify
retaining legacy per-`Term` owning boxes or graph-shaped detached ownership
while the selected vertical is being proved. The identical-word safe backend's
`ProcessHeap`-owned object blocks are an intentional algorithmic control.

## Completion condition

The migration contract is complete when every term family has one production
representation, every process heap edge is described by one collector layout,
every external edge is retained by one owner manifest, and every live term slot
is named by one root authority. Public Rust code sees branded borrows or owned
fragments, generated code sees direct process words plus explicit statepoints,
and VM multiplicity stays in semantic and attachment contexts rather than the
local projection hot path.

The safe collector and measured `unsafe-arena` then differ only in allocation
and collection mechanics. They use the same non-owning word, tags, headers,
roots, manifests, public API, and BEAM semantics. Safe-versus-arena property
tests are algorithmic differential coverage, not a permanent representation
fork.

At that point the old owning-word clone and drop machinery, stable-box ledgers,
ambient allocation mode, bit-48 ownership flag, graph-shaped detached term,
and temporary representation controls no longer exist in production.
