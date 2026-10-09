# Term and heap kernel migration

## Status and decision

Status: Selected by the
[runtime architecture ceiling-removal plan](../../plans/runtime-architecture-ceiling-removal.md).

ADR 0049 amends this design's physical and 5b transition contract. B5 is the
sole 64-bit RegionSet representation, and its production module, layout,
durable-owner proof, deletion train, and source-only rollback are fixed there.
Slice 5b is heap-only and has no dormant attachment arm; 5c may separately open
only a schema selected from fresh evidence. Slice 5b qualifies cold
descriptor payloads and references with owner generation, scope epoch, and
nonwrapping `DescriptorSlotGeneration`. That neutral third clock creates no
`RegionAttachment`, attachment occupancy, publication guard,
`AttachmentGeneration`, or receipt. Slice 5b also closes every reachable detached,
literal, public, metadata, and durable subsystem holder under `ExecutionWord`,
canonical Fragment, or an exact named owner. No generic `OffHeapTerm`,
owning-`Term` carrier, conversion authority, or holder correctness migration
survives for C2; C2 is Fragment and heap policy optimization only. Any section
below that calls B5 nonselected, resurrects B4 or tournament scaffolding, uses
the old 72-byte `ProcessHeap` or 784-byte `Process` density figures, defers a
durable holder to C2, permits a valid graph to be rejected at a migrated or
durable boundary, or places `AttachedFragment` in the 5b schema is superseded
by ADR 0049. The remaining word, owner, Fragment, root, and holder contracts
continue to apply.

ADR 0051 amends the sequencing contract. The safe production collector,
heap-copy-only Fragment installation, complete holder conversion, hard density
gate, and deletion of incompatible old owners close the core term cut. Optional
5c attachment, Fragment and heap policy, and a replacement unsafe collector
belong to the post-checkpoint continuation plan. References below to C2 name
that non-gating continuation handoff. Any section that requires an unsafe
collector comparison or default flip before the safe production cut is
superseded by ADR 0051.

[ADR 0041](../../decisions/0041-separate-execution-words-from-term-ownership.md)
closes the term, heap, and Fragment contract. Build authority, the process
execution-word encoding, typed root inventory, external-manifest nucleus, and
exhaustive family classifier are mechanically proved. The proof words are now
inert `Send + Sync` bits while projection and mutation authorities remain
thread-bound. The proof-only consuming structural seal now implements nonempty
typed roots, exact coverage, complete reachability, acyclicity, bounded
iterative work, and exact temporary-memory evidence. The ordinary
`ProcessHeap` embeds the sole eight-byte B5 `RegionSetOwner`. Its direct
spaces, qualified typed cold descriptors, stopped relocation, Fragment and
owned-input installation, direct construction, and collection compose with
the scheduler's complete `RootInventory`. The older Slice-4 attachment
carrier, incompatible owning-term and collector implementations, and temporary
migration selector are deleted; repository history retains them. Integrated
boundary, ownership, resource, failure, deletion, and build validation keep
file 02 acceptance open.

The selected representation is an ordinary product default. That switch
alone does not establish complete boundary or validation acceptance.

DREAM uses one 64-bit, copyable, non-owning execution word backed
by a compacting generational process heap, immutable transferable fragments,
and call-scoped Rust handles. Process-resident compound values use direct
addresses on the hot path. Resident mailbox values are heap-only. Module
literals retain exact activated VM and generation ownership. Preparation checks
that source qualification before installation into the destination heap.
Copied objects retain weak origin metadata qualified by the exact activation,
VM, and original Fragment object coordinate. Selected copying, collection, and
same-VM Fragment transfer preserve physical aliases for repeated literal roots
and subobjects. The metadata adds no tracing root, callable code owner, or
backing pin; collection rewrites surviving coordinates and removes dead entries.
Fragment ingress heap-copies into the receiver. Attached Fragment storage is
not part of the ordinary product; its schema and receipts remain optional 5c
work. Binaries, resources, and other independently owned payloads remain external to the word heap and are retained
through an owner-level manifest.

That is the completed-kernel contract. The private execution word is `Copy`
and has no drop glue from its first production constructor. It is private inert
`Send + Sync` storage, not projection, lifetime, root, or mutation authority.
Transferable sealed Fragments use the distinct `FragmentStorageWord`. A
family requiring external ownership uses a typed owner-level descriptor retained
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

The ordinary constructors and consumers now implement this selected authority.
The detailed precursor observations below retain the rationale and proof
sequence, not a second runtime or a pending default switch. Current production
contracts live in the term, GC, interpreter, and scheduler scope documents and
the [production cutover inventory](slice-5b-production-cutover-inventory.md).
Historical feature, owning-term, compatibility-root, and attachment descriptions
do not authorize those deleted paths.

## Why selection is now justified

This section records the pre-cut production control that motivated selection.
Its owning boxes, slabs, roots, and public facade are historical observations,
not the current ordinary implementation.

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

The current process region is reached through a thread-local raw pointer.
Production `RunLease` keeps the exact boxed resident alive and excludes Store
close or restoration while the pointer is installed, but a plain `Term`
carries no storage lifetime. Stable indirection protects the region allocation,
while the thread-local ambient allocator and lifetime gap remain symptoms of
the owning-word design. They are not part of the selected kernel.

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
`ProcessState`, the exact Store-owned `Process` and `Task`, the resident body,
inbox, timer wheel, and remaining Store containers make a newly retained field
fail to compile until it is classified. The outer process kernel additionally
checks its native-fiber and opaque Rust-host registries before minting the
execution-owner authority required by a running or hibernating scope. The
move-only authority retains shared borrows of those registries in the typed
zero bundle through collection. `RunLease` keeps the exact boxed resident and
the Store exclusively borrowed while `ProcessState` remains a disjoint mutable
owner, so registry mutation cannot make the absence proof stale while
collection rewrites process roots.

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

The default compositions distinguish mailbox placement per entry:
cross-scheduler delivery detaches a graph into per-node atomic owners, on-heap
delivery copies it into the receiver's young region, and off-heap mode retains
the detached graph outside process collection. The selected composition does
not preserve that layout distinction. Its transport carrier is imported into
one RegionSet-backed `ExecutionWord` mailbox representation in both modes,
including each live sequence-trace label.

For selected `message_queue_data = off_heap`, OTP-compatible exclusion is a
collection result rather than a storage arm. The scheduler identifies the
verified contiguous message and sequence-label root range. The collector marks
ordinary roots first, extends the same state through that range, and reports
only the direct graph and refcounted-binary payload newly reached by it. Graphs
shared with ordinary roots remain charged. Physical RegionSet sizing retains
the uniform owner while parallel max-heap limits use the exclusive delta.

The default path preserves behavior, but it makes a message graph pay
graph-shaped ownership and often a second graph copy. A flat immutable fragment
is the natural owner for that same boundary. It can attach to a receiver,
remain outside the moving heap while selective receive scans it, and either be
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
| Universal object table or owner lookup | Reject on the process hot path | Process list and boxed projection must not add a table lookup, lock, refcount, or allocation. External-space resolution may consult the process's validated cold descriptor directory. |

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
execution-word-external-proof-v0-historical: owner-slot=28,word-offset=33,table-generation=u64,global-replacement-epoch=u64
region-set-v1: owner-generation=u64,scope-epoch=u64,descriptor-slot-generation=u64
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
epoch, and per-slot `DescriptorSlotGeneration` outside the hot word. The term
domain and B5 owner provide those separate clock seams and independent
exhaustion terminals. Exclusive 5b descriptor installation publishes one
complete qualified payload before a reference can name it and rejects each
stale authority before access. Descriptor-slot reuse is sound only after a
major or explicit full trace of roots, reachable process interiors, descriptor
children, and native statepoints proves no old qualified reference survives.
No 5b reference carries an attachment receipt or ownership.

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

The scanner set is closed to cons, tuple, flat-map, float, bignum, VM-local
identity, and self-describing NativeRecord layouts. A cons cell has exactly two
term-bearing words. A tuple has one canonical
`ObjectKind::Tuple` header whose payload count is its arity, followed by exactly
that many term-bearing words. A float has one exact finite IEEE-754 payload
word, preserves signed-zero bits, and rejects infinities and NaNs. A bignum has
one closed positive-or-negative sign word and one or more little-endian `u64`
limbs. Its high limb is nonzero, and zero or a magnitude that fits canonical
i61 is rejected. Numeric payload words are scalar data, not term-bearing
edges. VM-local `Ref`/`Port`/`Pid` objects validate their exact scalar shells.
NativeRecord validates the checked `3 + 2*N` layout, canonical module, name,
and ordered field-name atoms, and the exact `0` or `1` export word. Only its
final `N` values are graph children. Seal resolves every Atom in tuple, cons,
and NativeRecord value ranges through the canonical registry without
interning; it resolves NativeRecord metadata separately without treating it as
graph edges. A flat-map or raw-`HamtMap` pair carrier requires an even field
count and preserves its exact alternating enumeration. Seal proves shape and
graph closure, not semantic key order or uniqueness. The raw carrier represents
no source HAMT nodes, routing hashes, cache, or allocation policy.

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
The index assigns two bits to every published word: none, boxed, cons, or
reserved. Validation consults that start kind before the boxed header becomes
the sole tuple, float, or bignum discriminator, or before checking cons extent.
An interior payload therefore cannot forge a start. Its 16-byte index owner
requests exactly `ceil(W / 4)` bytes per
segment, with at most three padding positions, and the complete segment record
is 56 bytes on the supported 64-bit target. This dense encoding is private and
may later yield to a measured sparse, paged, or hybrid representation without
weakening root typing, complete reachability, acyclicity, exact object coverage,
or O(1) validation. The lifecycle consumes the proof into
`FragmentBackingV1`, retains full checked `SegmentId` plus `WordOffset`
identity, and revalidates each root against that retained index without copying
or swizzling payload words. The old 512-segment and `2^24`-word stride is deleted with the attachment
proof it served.

`StructuralFragmentSealSuccess` owns the proof and report only at the return
boundary. Splitting it leaves no report, work counter, or temporary allocation
inside the proof. The local Fragment lifecycle joins only the proof and derives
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
term-domain publication is implemented. RegionSet attachment, production
attachment, and mailbox attachment are all closed: the Slice-4 guarded
attachment transaction is deleted, and 5c must reopen the question from fresh
evidence.

The same local Fragment lifecycle now implements the one-way
`SealedUnique` to `SharedImmutable` publication prerequisite with ordinary safe
`Arc` ownership. Shared owners cannot transfer, attach, mutate, or project raw
storage. Publishing roots constructs one complete batch that pairs the exact
owner with every opaque `RootId`; checked reserve, exact retained-root
validation, accounting exhaustion, and deterministic partial-construction
failure all return without changing the borrowed shared owner. Only the final
shared capability retires the backing, root group, validated manifest, and
registration. Private Binary, Resource, MagicRef, and ordinary External
identity proof builders can populate that manifest with one contained owner per
exact object locus; other admitted graphs keep it empty. This is not the full
5b Fragment lifecycle. A
separate inactive private
`HeapCopyTransit` now consumes the portable immediate, tuple, cons,
finite-float, canonical-bignum, dormant Fun, VM-local and ordinary External
`Ref`/`Port`/`Pid`, self-describing NativeRecord, structurally sealed flat-map
and topology-neutral raw-HAMT pair carriers, and joined Binary/BitBinary,
Resource, and MagicRef cohort into a complete replacement B5 allocation and
rewrites its explicitly supplied roots. Fragment map keys pass the shared
semantic schedule and exact duplicate check before allocation; every checked
size emits one canonical-at-build `ResidentFlatMapDescriptor`. Local identity
shells preserve their numeric shape and bind to the exact Fragment VM during
same-VM admission. Ordinary External identities retain one exact same-locus
node-incarnation owner through copy and retirement. External provenance inside
MagicRef follows the full-shell MagicRef law.
Each joined Resource locus becomes one fresh cold `0x87` descriptor and
qualified `INITIAL` slot. Same-locus aliases share an Arc edge, pointer-equal
distinct loci remain distinct, and rollback preserves state without invoking
explicit close.
Each joined MagicRef locus becomes one fresh cold `0x84` descriptor and
qualified `INITIAL` slot. The exact Ref provenance and complete payload shell
survive rollback and movement without invoking save or recovery.
Remaining graph families, production transfer consumers, the exhaustive
`RootInventory` join, and durable holders stay open. The same cohort also
admits selected finite-float and canonical-bignum roots through the private
persistent-map semantic adapter. The historical public `InTransit` attachment
transaction is deleted.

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
- `RegionSetOwner` validates and retains the mutable process heap, qualified
  resident descriptors, and external payload leases that its words may
  reference. Fragment and literal lifetimes use their separate exact owners.
- A non-cloneable exclusive execution/collection authority grants mutation of
  one exact process, owner generation, scope epoch, and root scope. C1/V1a can
  mint that abstract authority only from C3's production `RunLease`, the sole
  scheduler execution and collection mint.
- A public root scope grants only call-bounded semantic projection and
  construction, never direct access to a raw word or owner table.

The canonical B5 `RegionSetOwner` storage and projection core belongs in
layer-4 `dreamvm-term`. Layer-6 `dreamvm-gc` embeds exactly one owner in
`ProcessHeap` and selects allocation and collection policy. V1a replaces the
safe young and old vectors and old `HeapRegions` authority atomically in slice
5b. It never
adds an eight-byte owner beside them. The owner cannot live in
`ProcessRareState`, a scheduler table, or a PID-indexed table.

Every private B5 owner has fixed direct spaces and qualified cold descriptor
slots plus variable records in the same coallocated RegionSet allocation.
There is no selected lazy-page or second owner authority. Embedding that sole
owner in `ProcessHeap` remains part of the atomic 5b cut, while attachment
storage remains an unselected 5c extension. Resizing, placement, and density
policy remain later measured choices over this one physical authority.

Three nonzero, nonwrapping clocks are separate types and authorities:

- `RegionOwnerGeneration` identifies one `RegionSetOwner` lifetime;
- `TermScopeEpoch` identifies one projection, collection, or publication
  scope; and
- `DescriptorSlotGeneration` belongs to one cold descriptor slot and advances
  only on reuse.

No clock substitutes for another. Exhaustion terminalizes the owner, refuses a
new scope, or retires the slot permanently. The global epoch in the generic
manifest proof is not a production replacement for these clocks.

The owner and its stable blocks may be `Send + !Sync`; they are not running
access. `TermScope`, `TermRef`, resident builders, any future 5c publication
guard, the exclusive RegionSet execution or collection authority, and C3's
future `RunLease` remain `!Send + !Sync`. A later resident owner may become `Send`
only through a consuming quiescence transition that publishes every root and
continuation, ends every scope and lease, and removes or pins thread-affine
fibers, yielding BIF continuations, ports, and active native attachments. The
destination consumes that sealed core before minting new local access. This is
a C3 contract dependency, not a claim that C3 resident integration exists.

Ordinary process projection tests the low tag, validates the candidate against
the owner scope, and derives its local pointer from a fixed live process space.
It does not discover provenance from arbitrary address ranges or consult a
VM-global table. It proves range, alignment, exact object start, and boxed or
cons shape in owner-local O(1) work. It performs zero descriptor-page or
VM-domain work and no lookup, lock, reference count, allocation, atomic
operation, counter update, or VM-count-dependent branch. Observability remains
off this hot path. An external reference resolves only after its tag selects
the cold descriptor path, where owner generation, scope epoch,
`DescriptorSlotGeneration`, payload kind, bounds, object start, and shape are
validated before the offset is used.

The VM identity runtime-owner group claims one `TermDomainState` exactly once,
and one shared scheduler `Environment` owns it: open, closing, and terminal
state, nonwrapping owner and scope generation coordination, and terminal-state
coordination. Each scheduler holds one
non-cloneable term-domain lease. `TermDomainState` never owns, discovers, or
projects process RegionSets. Closing nonblockingly seals new lease, owner,
scope, and descriptor-slot admission. Each scheduler drops its
scheduler-owned `ProcessHeap` values, their `RegionSetOwner` values, and its
other local term stores before releasing the lease. A 5c publication guard, if
selected, must borrow and drain under that same lease. Releasing the final term
lease closes and terminalizes the term domain exactly once. Only afterward may
the runtime owner terminalize VM identity.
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

The private Fun descriptor stores complete dormant value metadata, optional
normalized same-VM creator provenance, and environment words in order. It owns
no callable-generation lease, loaded code module owner, native binding,
artifact, cache, or lookup capability. Invocation authority remains in
CodeServer and is acquired only by an admitted runtime call route. The
flat-map descriptor stores pair count and ordering metadata; its children are
alternating keys and values in pair order. The native-record descriptor stores
record metadata and field names; its children are values in definition order.
These family-specific layouts are the scanner contract, not conventions
interpreted by a generic payload visitor.

The private selected B5 precursor now realizes the exact resident subset for
big ints, finite floats, ordinary refs, Funs, ports, pids, flat maps, and
native records. Its locator codes are the corresponding
`owner-descriptor-v1` codes.
Big-int digits and native-record field names clone fallibly before
publication; identity records clone the concrete identity value and therefore
retain its exact VM or external-node lease without lookup. The scanner table
is exhaustive across `MigrationTermFamily::ALL`. It admits tuple and cons
direct storage and those concrete descriptor records. The binary prerequisite
gives binary and bit-binary direct storage two exact forms. Ordinary and
derived Repacked values through 512 bits are inline and have no lease charge.
An exact whole small NativeResource Binary or frozen Writable may retain its
required owner; other small derived windows remain inline. Larger windows name
a concrete `BinaryLease` by its qualified cold slot. That slot is
owner-local BinRef identity; its `Arc<[u8]>` is only the potentially shared
payload. Two windows naming one slot charge once, while two slots over one Arc
charge twice. Cross-owner copy must mint a destination slot even when it shares
the payload. A typed match-context descriptor exposes one direct binary source
and its checked cursor, so a cursor-only root retains the exact lease.

The bounded nonrecursive scan is cycle and DAG safe, validates exact starts and
every typed edge, and reports one charge per reachable lease slot by its young
or old generation. Traversal bounds, scratch allocation, and generation totals
are checked and reject without changing source authority. Stopped relocation
clones each source lease once through the stable descriptor-slot bijection and
does not use Arc pointer identity. The private descriptor captures an immutable
owner from Ordinary, NativeResource, Writable, and Repacked storage. Only an
exact whole byte-aligned small NativeResource value or exact whole small frozen
Writable remains leased through 512 bits; small derived windows stay inline,
while larger checked subranges remain valid. Accessible bytes and bit extent
are distinct from the immutable retained-byte charge. Writable capture freezes
Untouched or Used pin state without later owner-count recomputation, and
migration-only Repacked metadata preserves a Writable root and its captured
charge without making Repacked a forced-small form. Ordinary payloads carry
`Arc<[u8]>`. A closed native-resource variant carries one
`NativeResourceBinaryLease`, whose BinRef identity is distinct from its
retained allocation identity. The term-layer
manifest exposes only exact `Ref`, payload `TypeId`, and resources-only checked
recovery. It carries no byte-provider, finalizer, down callback, registry
lookup, raw reconstruction, or general owner interface. One higher-ranked
selector is consumed into a yoke and never retained as a callback. The
resources crate supplies the sole production manifest and construction paths,
enforced by a structural source guard. Relocation memoizes the qualified source
lease, so aliases and repacks preserve one allocation-manifest edge while two
selectors over one allocation remain distinct chargeable leases. Exact layout
guards retain 16-byte `BinaryStorage` and 32-byte binary, bit-binary, and match
context records. Ordinary builds retain the 16-byte retained-root and 56-byte
retained-storage layouts. Under the migration feature, pinned-Writable root
metadata makes those layouts 32 and 64 bytes, while the private resident binary
descriptor grows from 24 to 32 bytes. Each occupied binary slot therefore adds
eight descriptor bytes and costs 48 bytes for its slot plus record. The cold
resource path requests one 56-byte lease allocation. Its retained wrapper
requests 72 bytes ordinarily and 80 bytes under the migration feature on the
pinned toolchain. These allocation requests are distinct from the 56-byte and
64-byte payload layouts. None changes `ProcessHeap` or production binary-vheap
authority. The private Fragment heap-copy path consumes the validated join:
inline values become direct B5 windows, and each distinct leased locus becomes
a direct window plus one fresh INITIAL qualified support slot containing a
Young lease. Aliases to one locus share its slot, while distinct loci over one
root remain distinct. The source manifest stays authoritative through
preparation and retires only after rollback or publication.

One private consuming stopped transaction now uses the same exhaustive
nonrecursive trace for binary-vheap observation and collection. Its transient
marks select both direct objects and cold descriptors, including support-only
binary leases reached from windows. It validates roots, exact starts, object
tails, family admission, descriptor children, owner coordinates, and slot
generations before constructing a compacted candidate. Young survivors remain
young, old survivors remain old, and both section capacities are preserved;
the transaction chooses no promotion, remembered-set, resizing, or shrink
policy. Descriptor moves advance the generation of the destination slot, with
exhaustion rejected during planning before allocation or payload cloning. The
complete candidate is retraced before one handle swap. Success returns the
rewritten roots and sole replacement owner. Every failure returns the original
owner and roots byte-for-byte, and rollback clones retire without mutating the
source. After commit, unreachable Arc-backed payloads and the replaced owner
retire once.

The private `0x85` Fun carrier is complete for dormant local and external
values. Structural Fragment sealing validates canonical metadata and ordered
environment fields. `PersistentMapStore` applies the current local and
external equality, hash, and order laws without including observational
metadata. Fragment heap copy creates one value-only resident descriptor,
rewrites its children iteratively, and includes it in relocation, collection,
rollback, retirement, layout, allocation, fault, property, and
strict-provenance evidence. Production holders, public Fun and ETF surfaces,
cross-VM rebuilding, and invocation remain separate boundaries.
MagicRef now has a private cold `0x84` B5 descriptor that preserves every
currently constructible `Ref` shell and the complete opaque payload, including
an optional save hook. Internal references must match the B5 VM and External
references retain their exact provenance. B5 never invokes save or recovery.
The private MagicRef Fragment manifest carrier and copy join preserve exact
locus identity and the full payload shell. A separate restricted join now
admits exact same-VM Internal MagicRef numeric shells to the private
`PersistentMapStore`, where they share ordinary-reference equality, order, and
hash. The Store never receives the `Ref` or payload, adds no direct or
additional per-Magic payload owner edge beyond the existing retained Fragment
manifest, and invokes no save or recovery. External MagicRef provenance rejects
inside complete semantic validation before hashing, comparison, or publication.
The legacy Fragment source remains test-only, and production MagicRef holders,
roots, and copy consumers remain open.
The private resource family now has an exact `0x87` resident descriptor
retaining one `ResourceRef` Arc identity. Build, relocation, collection,
rollback, receiver loss, and terminal retirement preserve that identity and
never invoke explicit close. This is not a production constructor. The private
Fragment carrier and heap-copy join now preserve the same identity and terminal
law. The private `PersistentMapStore` semantic adapter now borrows that joined
identity through an opaque pointer-only projection for roots and admitted
descendants. It creates no `ResourceRef` edge, cache, close authority, or
materialized term. The Resource Fragment source remains test-only and inactive;
production Resource holders and root integration remain open. HAMTs now have
their detached physical B5 descriptor and topology-neutral Fragment pair
carrier but still need production adapters around `PersistentMapStore`. This
is current private implementation evidence, not a production constructor,
holder cutover, production Resource holder or root integration, or a claim of
unrestricted fresh-input family closure. The current build path does not yet
establish arbitrary graph admission, so a successful stopped collection proves
closure only for the already admitted physical universe. Production usage
accounting, cross-owner destination-lease minting, Fragment and message
transfer, alias-sensitive introspection, and complete five-word binary-vheap
adoption remain joined to the holder cut.

Every field in a migrated cons or tuple can contain any BEAM term, so every
deferred family must have its descriptor before the first constructor changes.
A descriptor with mutable execution-word interiors exposes them to the exact
scanner. An immutable interior may contain only owner-relative values.

#### Persistent map store

The first prerequisite closes root ownership. A
`PortableImmediate` stores one canonical i61 integer, canonical
`erly-symbols` atom, or nil and has no boxed or non-value constructor. A
compound `PersistentRoot` consumes one complete `SharedFragmentRootGroup`,
validates every capability against one backing, selects one semantic `RootId`,
and collapses the batch to that ID plus one canonical shared owner. The backing
continues to own the complete `RootGroup`, so internal DAG and multi-root
sharing stays inside one unpartitioned retirement cohort without retaining a
vector of redundant per-root `Arc` capabilities. Cloning the root shares that
cohort across private persistent versions. Checked validation, deterministic
faults, property schedules, strict-provenance Miri, UI boundaries, and exact
64-bit layout guards cover that precursor.

A separate root-only constructor consumes one same-VM Store into an opaque
nested-map owner edge. The sibling root module may clone only that opaque edge
for root ownership and test its VM and storage identity; only the Store module
may borrow the Store through that edge or mint accounted semantic-operation
clones. The detached B5 descriptor's own Store `Arc` is separate. Fragment
FlatMap and topology-neutral raw-HamtMap pair carriers may now inhabit the
selected Fragment graph and share one semantic normalization schedule.

The closed admitted-universe store is now implemented beside it. One exact VM
owns an immutable map built by the shared private 16-way OTP-shaped HAMT
kernel and fixed DREAM-local semantic hash stream. Nodes path-copy, collisions
exact-compare through a persistent fixed-fanout sequence, changed-value
replacement installs the whole incoming key and value pair, and values retire
independently. The owning cursor uses a fixed 17-frame HAMT route plus a
checked 21-frame collision path and reserves no heap storage. For Fragment
roots, absent-key
publication requires sole backing ownership and distinct backing identity
across key and value. Since no backing `Weak` or clone seam escapes, observing
a strong count of one while consuming a Fragment root cannot race upward. Old
versions, lookups, and cursors retain entries through ordinary `Arc` edges and
release them exactly when their final handle drops.

One private semantic-source seam exposes a root, borrowed object-header
metadata, and indexed value projection. Its reusable fallible workspace
supplies exact equality, ordering, and a private equality-consistent routing
hash without assuming Fragment-contiguous fields. `PersistentRoot` is its only
production Store-root adapter. The borrow-only `FragmentHeapCopySource` is the
second restricted consumer and feeds only the copy policy of the shared map
schedule before B5 rebuild. It retains no Store, owner edge, or schedule.
Selected finite-float, canonical-bignum, same-VM local
identity, joined local MagicRef, Resource, Binary, and BitBinary roots and
descendants use the same Fragment cohort. Their
allocation-free semantic views preserve exact float bits, project one
canonical sign plus little-endian `u64` limb stream across Fragment and
`NumBigInt` sources, project one validated identity numeric shell, or expose
only significant binary chunks and length. Local
references normalize trailing zero words and compare high to low, ports compare
by id, and pids compare serial then id. Test-only exact-VM current `Term` and
independent arena adapters cover the admitted scalar, tuple, cons,
native-record, flat-map, proper-list, improper-list, and DAG shapes. NativeRecord compares
module, name, export,
arity, every canonical field-name atom in definition order, then every value,
matching pinned OTP 29. Only values enter iterative graph tasks, and sealed
indexed metadata and value access stays O(1) without a cache or another owner.
Direct nested Stores and Fragment maps use map rank,
representation-independent hash and exact equality, then size, every key, and
every corresponding value. Flat Store versions use retained physical lineage;
dynamic HAMT Store versions and Fragment maps use a current semantic schedule.
One operation-scoped iterative
engine discovers both representations at any admitted depth, prepares every
key schedule once, and never recursively calls whole-Store hash or comparison.
It reports and unconditionally clears every transient Store or Fragment edge
and workspace buffer. Bulk preparation prunes value-only and duplicate-loser
schedules, retains only selected-key ownerless schedules, and reserves the
complete two-key graph union before disabling semantic growth. Ordinary
External `Ref`, `Port`, and `Pid` shells join exact Fragment-manifest
node-incarnation owners. The semantic engine borrows only their canonical
metadata and hashes only their numeric shells; external MagicRef provenance
still rejects during complete semantic validation before hashing, comparison,
or publication, and foreign-VM roots reject before semantic work.
The current-`Term` and scoped-execution production adapters and the remaining
deferred families remain open. This does not close the complete
representation-neutral semantic-kernel row. The routing seed and node layout
are private and rebuildable.

One VM-bound `PersistentMapScope` now provides the corresponding private
caller-owned ordered materialization. Flat Store versions retain their
build-time physical ordinals through exact Flat insertion, replacement, and
removal transitions. HAMT versions derive current semantic order and demote at
the threshold into a fresh current-canonical Flat lineage. Materialization
collects borrowed entry references, follows that representation lineage, then
clones every selected key and value root exactly once after all reserves and
semantic work succeed. The result contains only root pairs; the store retains
no additional order schedule or cache and its bounded default cursor is
unchanged. Its report names retained row length and capacity, the 24-byte
vector control, 80-byte row payload, root and Fragment, nested-Store, or
portable-atom edges,
requested Fragment bytes, the two root-clone operations per row, semantic
comparisons and work, and the transient reference, index, merge-scratch, and
workspace peaks. Clone operations split exactly into one key and one value per
row, then into Fragment, nested-Store, portable-atom, and inert-immediate edges.
Allocator
headers, hash-table bucket storage, and RSS stay explicitly unavailable.
Faults at every transient or lineage reserve, semantic workspace growth, and
every partial root clone leave the immutable store and its owners unchanged.
Materialized roots
outlive replacement, removal, and source-store retirement, then retire when
the caller drops the result. This closes no public ordered-map surface,
production `HamtMapStorage` source-node adapter, production retained-map input
adapter, deterministic ETF path, or production holder.

The same borrowed-order authority also serves one private VM-scoped exact
whole-Store comparator. A foreign right Store rejects before length
observation. Unequal lengths return without allocation; equal nonempty Stores
reserve two borrowed-entry vectors, two order vectors, and one shared merge
scratch when either side is dynamic, then reuse one fallible semantic
workspace for ordering and comparison. Flat lineage requires zero sort
comparisons. Every key is compared before any value, and the first difference
returns immediately. No root, owner, Store, or VM edge is cloned or retained.
The detached report separates both ordering comparison counts, key and value
counts, five vector capacities, semantic work, and the known transient peak.
Allocator headers, hash-table bucket and control storage, and RSS remain typed
unavailable.
This implements DREAM's exact admitted-universe map total order under the
pinned OTP 29 size, representation-owned keys, then values operator law. It does not expose a
public comparator or reproduce OTP exact-mode `cmp_term/2`'s flat-map
atom-index shortcut. The production `HamtMapStorage` adapter, production
retained-map input adapter, arithmetic ordering, ETF, formatting, public hash,
and cross-VM rebuilding remain open.

The 64-bit store evidence pins 40-byte roots, 88-byte direct-root entries,
16-byte children, a 48-byte store, a 968-byte owning cursor, and a 2,448-byte
physical topology walker. Observations
split retained lineage allocation, HAMT, VM-domain, Fragment-backing, and
portable-atom `Arc` edges. Semantic work
reports visit counts, peak task, digest, memo, equality-stack and equality-set
lengths and capacities, plus only the known scratch payload lower bound.
Hash-table bucket and control bytes and allocator headers are explicitly
unavailable; no RSS claim is made. The pinned OTP 29.0.5 map vector confirms
last-wins construction, lookup, replacement, removal, and length for the
admitted universe. Point replacement installs the whole incoming key and value
pair. Bulk construction separately keeps the first strict-key position and
rightmost value.

Fresh bulk construction computes an explicit comparison bound from selected
keys only. Fewer than two selected keys require no pair workspace. Otherwise,
for distinct selected keys i and j with object counts Ni and Nj and maximum
object arities Ai and Aj, it takes the maximum Ni times Nj pair visits and one
plus the maximum Ni times Nj times min(Ai, Aj) task slots. Direct nested-map
signatures additionally bound the complete two-key union of Store, entry,
dependency, ordered-index, hash, and pair workspace before growth is disabled.
Values and duplicate losers are excluded. A 64 MiB ceiling covers only the
known payload of those prepared workspaces; exceeding it returns typed
`SemanticWorkspaceLimit` before candidate owner allocation. Hash-table
buckets, control bytes, allocator headers, and spare capacity remain
unavailable, so the ceiling is neither an RSS nor a total-allocation claim.

Production `HamtMapStorage` still owns `imbl::HashMap<Term, Term>`, a local
`RandomState`, `OnceLock` ordering state, and an O(n) retained default-iteration
snapshot. The private `0x8b` `HamtDescriptor` now owns one
`Arc<PersistentMapStore>`, one semantic-authority edge, one resident-origin
overlay edge, and one owner-local binary-lease generation in 40 bytes. The
detached form has no mutable execution children. An unpublished purpose-private
Hybrid form reaches shallow key and value execution words through separately
traced `ResidentMapOriginDescriptor` records. Fresh descriptors start Young.
Stopped relocation and collection retain the immutable edges, rewrite resident
origin tokens, and preserve an existing descriptor's generation, while
repeated descriptors preserve store aliases and Fragment manifests remain
detached ownership rather than collector word slots. Record locus, owner,
scope, slot generation, initialized-prefix
rollback, and source/candidate terminal laws use the same B5 checks as every
other cold descriptor. Raw Fragment HamtMap pair carriers instead normalize to
`ResidentFlatMapDescriptor`; production `HamtMapStorage` admission remains
open.

The physical join keeps detached HAMT inputs separate from resident descriptor
inputs and validates input order, exact VM provenance, and the Store's neutral
binary-lease census before publication-marker clock advancement or raw B5
allocation. Binary and BitBinary roots use one manifest-joined bit-only
semantic view. The Store census includes all
leases retained by each complete Fragment manifest, even when the selected
root is another admitted family, and sums per-lease retained words before
aggregation. One iterative authority deduplicates Store identity, physical HAMT
allocation identity, and Fragment backing identity across the nested Store DAG,
while independent manifests over one payload remain distinct leases. Its
detached report separates three identity-table controls, the borrowed Store
worklist control, capacity-backed payload, and the physical walker. Hash-table
bucket and control allocation, allocator headers, and RSS remain unavailable.
The census carries no generation policy. Traversal-bound validation calls the
same fallible census but contributes no charge; the reachable trace folds the
neutral totals once under the descriptor's Young or Old generation. One
reachable descriptor alias charges once, while distinct descriptors over the
same Store charge separately. Raw B5 requested bytes remain separate from the
descriptor's known Store allocation, representation-specific semantic edges,
and Hybrid overlay and origin topology.

HAMT maps use a detached exception to these child-owner forms.
`HamtDescriptor` owns one `Arc<PersistentMapStore>` and exposes no mutable
process word slots of its own. Its detached form presents an immutable HAMT
interface under a `PersistentMapScope`; node layout, fanout, routing-hash width
and seed, and allocation strategy remain private and reversible. The
term-layer point-update kernel also has an unpublished purpose-private Hybrid
form. It combines the immutable Store base with a semantic plan and an overlay
whose tokens reach separately traced `ResidentMapOriginDescriptor` key and
value words. Relocation rewrites those tokens through the destination
inventory, and physical traversal, census, and consuming drop include the
overlay and origin graph. Production construction and final BEAM-visible
publication remain closed until every composite-map consumer is joined. HAMT
key and value entries in the detached Store contain direct roots of these
forms:

```text
PersistentRoot::Inline(PortableImmediate)
PersistentRoot::FragmentRoot(SharedFragmentRoot)
PersistentRoot::NestedMap(PersistentNestedStoreEdge)
```

Only portable small integers, atoms, and nil use `Inline`; admitted compound or
boxed Fragment objects use a Fragment root, while a direct nested Store uses
the opaque `NestedMap` arm. Structurally sealed FlatMap and topology-neutral
raw-HamtMap pair carriers use the Fragment arm. A key and its
independently replaceable value cannot share one Fragment backing: retaining
the key after an update must not retain
the old value graph or its manifest. A multi-root Fragment is permitted only
within one semantic lifetime unit, such as one compound key graph or one
compound value graph whose roots retire together. Sharing across independently
replaceable entries requires a later selected partitioned backing and manifest
whose partitions retire independently. The scope supplies the exact VM
semantic domain and sealed owners and permits typed projection failure. Store
nodes contain roots, routing hashes, and positions, never `Term`,
`OffHeapTerm`, `ExecutionWord`, or a process borrow.

One iterative semantic kernel currently projects persistent roots in
production and current `Term` plus an independent arena in tests. `exact
map-key equality` is its
named key operation and always means `=:=`. Numeric types remain distinct,
positive and negative float zero remain distinct by bits, compound keys recurse
exactly, and nonfinite floats fail store admission. Nested map equality and
hash do not depend on HAMT topology or insertion order. Ordering follows the
immutable Store version's representation lineage: Flat versions retain
physical order across identity activation, while HAMT versions derive current
semantic order. Valid DAG sharing remains valid. Safe immutable consuming
construction cannot form a cycle; the private iterative engine rejects a
synthetic or corrupt `Visiting` state instead of recursing.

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
allocate no Fragment. Identity is only a fast path. A changed existing-key put
installs the whole incoming key and value pair. An exact same-storage value
reuses the exact HAMT root and returns the incoming pair unused. An absent-key
put converts key and value into independently retireable backings, acquires
every lease, computes the routing hash, and builds the candidate path before
atomic publication. `update_existing` raises the OTP `badkey` exception
without publication when absent. Bulk source construction keeps the first
strict-key position and rightmost value, merge makes the right-hand value win,
and ETF rejects an exact duplicate.

Default `keys`, `values`, `to_list`, and iterator order is unspecified. The
default iterator holds a bounded path cursor rather than an O(n) snapshot.
The private admitted-universe precursor can materialize caller-owned root pairs
in BEAM key order, but no public map, custom iterator, or deterministic ETF
consumer uses it yet. Persistent schedules and caches retain only roots or
positions.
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

Each occupied 5b cold descriptor slot contains one complete qualified payload.
Exclusive owner or collection authority installs payload kind, bounds, exact
owner or manifest, and roots while the slot is unreachable, assigns or
advances its nonwrapping `DescriptorSlotGeneration`, and only then permits a
reference. Projection revalidates all three clocks and the complete payload
before interpreting an offset. The reference is nonowning and contains no
receipt. Storage, roots, and manifest authority are never published or retired
through parallel tables.

`RegionAttachment`, publication guards, attachment occupancy, attachment
generations, attached receipts, and attachment-specific ownership have no
implementation. The Slice-4 candidates that explored them are deleted.
Slice 5c must remeasure current main and select its schema before extending the
neutral `DescriptorSlotGeneration` law to attachment occupancy. Direct process
projection enters neither cold descriptor nor future attachment state.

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
- exact literals and any 5c-selected attached fragments are immutable spaces
  and are not rewritten by ordinary process collection; and
- descriptor retirement cannot occur while a live qualified process word
  names that slot.

Descriptor retirement and reuse remain unavailable until one major or explicit
full trace covers every typed root, reachable process interior, resident
descriptor child, and native statepoint. A minor trace cannot establish slot
reuse. Per-slot `DescriptorSlotGeneration` advances only on reuse and never
wraps. If 5c selects attachment, its separate retirement law additionally
covers attached handles, manifests, and typed quiescence under the same neutral
slot qualification.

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
slot only if 5c later selects that schema; the Fragment never embeds that
process-local slot. Slice 5b copies into heap storage.

`FragmentBackingV1` uses the full checked `SegmentId` plus `WordOffset` as its
correctness identity. Its dense directory and each retained
`SealedFragmentSegment` support exact root and edge resolution without a
512-segment or `2^24`-word Fragment bound. The two-bit start index remains the
compact O(1) correctness baseline. The old packed coordinate, which covered segment indices `0..=511` with local
offsets `0..=2^24 - 1`, is deleted with the attachment view it served. Every
canonical Fragment root shares and retires normally regardless of extent.
Sparse, paged, and hybrid alternatives remain private later measurements for
full and tiny segments.

Every initialized local object is reachable from the exported-root union. A
Fragment may preserve arbitrary DAG sharing, including descendants shared
between roots, but it never publishes a local cycle. Unused allocation capacity
outside published segment extents is retention slack only when no initialized
word or object remains there. An initialized object not reached by a root is
malformed storage rather than slack.

The authoritative 5b lifecycle is consuming. `Building` seals to
`SealedUnique`; a unique owner moves through the private `HeapCopyTransit` or
is explicitly shared as `SharedImmutable`; heap-copy installation consumes the
transit owner; and cancellation, failure, final drop, or completed copy reaches
terminal `Retired` exactly once. No 5b state is attached or integrated.
Failure cannot roll back to an earlier state and release the same manifest
twice.

`AttachedUnique`, `AttachedShared`, `Integrated`, publication guards, attached
receipts, and the policies for retention, adoption, and integration are 5c
questions with no implementation. The Slice-4 candidates that once explored
them are deleted; repository history retains them. Slice 5c must rerun
current-main layout and retention evidence before selecting any of them. A selected attachment would extend the
neutral `DescriptorSlotGeneration` law and publish complete occupancy before
minting a handle; it cannot invent a parallel attachment clock in 5b.

Known-size builders reserve an exact flat owner and publish valid headers only
after every field and manifest entry is initialized. Unknown-size one-pass
builders use segment-relative references so growing the segment list does not
rewrite prior words. Sealing rejects process-direct values, interpreter
non-values, transient control states, foreign segments, bounds errors, and
wrong object shapes. It also rejects empty root tables, raw or synthetic root
words, initialized orphan objects, local cycles, and any object kind without an
exact immutable scanner. The structural candidate admits cons, tuple, finite
float, canonical bignum, VM-local `Ref`/`Port`/`Pid`, and self-describing
NativeRecord objects and performs zero seal copies or swizzles. An input that
cannot size or remain segment-relative needs a separately measured pre-seal
builder normalization pass before it can become that candidate. Such a pass
cannot be hidden in structural-seal work or publication. Historical 5c
attachment projection remains tuple/cons-only. Attachment itself is always
zero-copy if 5c selects it; 5b remains heap-copy-only.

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
`SealedUnique` releases every entry not already transferred. A
non-final shared drop changes only shared-owner authority; the final
`SharedImmutable` owner releases the manifest exactly once. A later 5c attached
shared state must preserve that same terminal if selected.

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
seams are deleted. Scoped copy, borrow, and `TermBuilder::install_owned`
replace them in 5b. If 5c later selects attachment, it may add
`TermBuilder::attach_owned`. Cross-VM conversion uses the destination factory
rather than reinterpreting the backing.

`NativeCall`, `BifArgs`, `ExecutionWord`, `YieldingRootId`, the interpreter
root slab, and prepared build plans are kernel capabilities, not the intended
native authoring API. Native application code uses typed `Decode` and
`Encode`, the public `Bytes` binary wrapper, and `OwnedTerm` for retained
dynamic values. Internal BIF implementations use scoped `TermRef` projection
and the standard return and raise verbs. The selected lower and lexical BIF
facades now lend a byte-aligned lease through a higher-ranked callback and use
a 64-byte call-local fallback for inline packed binaries. Neither surface
coerces a match context or exposes a word, lease, owner, or storage descriptor.
Owned and caller-buffer copies reuse that authority. Public `Decode` returns
owned Rust values; scoped binary projection does not expose a borrowed SDK
decoder or a runtime storage capability.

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
retired. Slice 5b resident mailbox storage is exactly
`Heap(ExecutionWord)`, a mutable `RootInventory` slot. It has no Boolean, raw
term, parallel Fragment queue, dormant attached arm, tag, constructor, branch,
or size cost. If Slice 5c selects attachment, it extends the complete major or
explicit full trace with typed quiescence, receiver-exit cleanup, attachment
retirement and reuse, current-main layout, and density evidence before opening
a heap-or-attached schema.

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

Unique publication with heap-copy installation is the 5b policy. Slice 5c may
open attachment retention after selecting it and passing its tracing,
quiescence, receiver-exit, retirement, reuse, and density proofs. C2 may select
explicit sharing, integration, adoption, chunking, and placement from counters.
Slice 5b has already applied the Fragment and completion laws to spawn, timers,
distribution, ETF, ETS, persistent terms, native inboxes, sockets,
resource-retained state, term-valued VM settings, and every other
inventory-named durable owner. C2 converts no remaining holder.

### Suspension completion and resident continuation state

The selected trap future is `Send` and yields only:

```text
TrapCompletion::Resume(Box<dyn ResumeRecipe + Send>)
```

`OwnedException` uses `OwnedTerm` for every term field. A `ResumeRecipe` owns
typed `Send + 'static` plain data and may retain `OwnedTerm`,
`OwnedException`, or exact detached resources. Owned results travel inside
that one recipe rather than through a second completion arm. The recipe
consumes itself under a `ResumeContext<'_>`, constructs through that context's
`TermBuilder`, and returns only a `Returned` or `Raised` disposition after
destination installation. It cannot return or retain an `ExecutionWord` or
`TermRef`. This preserves two efficient producer shapes: move a complete owned
graph inside a recipe, or publish typed data and exact detached resources and
construct the result on the scheduler.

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

The current selected production consumer is
`dreamvm_native:get_state/1,2`. Its `sys` request, reply alias, monitor, timer,
retained reply, receive trace, and destination return form one terminal: retry
does not resend or reinvoke, and cancellation or owner exit publishes nothing.
The selected BEAM send boundary follows the same ownership rule for `Send` and
`erlang:send/2,3`: authored targets, payload and return roles, ordinary trace,
and sequential trace are admitted once and retained through destination
settlement. The ordinary runtime uses these same selected protocols. The old
mailbox callback, owning result event, and legacy send-staging authority are
deleted; integrated terminal validation remains required before acceptance.

`YieldingBifContinuation` and `DeferredMessageBuilder` remain process-owned,
non-`Send` resident state, but their root contracts differ. A selected yielding
continuation retains only scalar or host-owned state and opaque
`YieldingRootId` values. Its interpreter-owned generational slab stores the
execution words and exposes only occupied slots to `RootInventory`; the
continuation has no selected word visitor. While the process is withdrawn, the
scheduler constructs one destination-scoped resume context and runs one slice.
Binary windows are lent through an HRTB callback from the installed slab root,
and paired comparison validates both root identities before nesting two such
callbacks. Same-root pairs are valid; a stale, released, foreign, malformed, or
unavailable side invokes no semantic callback. Map or term builds join the
slab's local ordinals to the complete running inventory before publication.
Yield restores the continuation, completion retires it before dispatcher
replay, and the reported slice charge is applied once. A selected deferred
builder retains
its exact `ExecutionWord` fields and supplies the immutable count and complete
mutable enumeration. Neither protocol is converted to a Fragment or hidden
behind an uncounted root exemption.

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

The temporary representation selector and incompatible `unsafe-arena`
implementation are deleted. Ordinary builds use the same B5 owner, inert
execution words, typed roots, and safe collection algorithm. Fixed cons slabs,
the thread-local allocator, stable box ledger, and bit-48 ownership flag remain
only in source history. No feature selects an old owning runtime or a second
process-heap authority. Current family descriptors live under the selected
owner and retain explicit child roots and external leases.

Continuation may later open a replacement unsafe allocator and collector only
when attributed production cost supplies a named question and a fresh ADR 0009
packet supplies a threshold, budget, stop condition, and safe peer. That
algorithm must preserve the identical word encoding, roots, manifests, public
API, and BEAM semantics. It cannot restore the deleted arena authority or add a
second production heap owner.

A permanent old owning-word control, per-process representation switch, or
mixed-tag implementation for a migrated family is not an accepted outcome.

## Breaking circular prerequisites

The earlier work correctly prevented premature integration, but several open
items no longer need to block each other.

### Representation before final tuning

Select the semantic word and owner contract now. Prove the exact tag and header
encoding as the first implementation artifact. Heap growth, promotion age,
fragment thresholds, and remembered-set shape are measured behind that fixed
contract. They do not justify multiplying representation arms.

### Heap before a general fragment subsystem

The first vertical owns the complete correctness Fragment path rather than
waiting for later policy work. Slice 5b supplies build, seal, unique and
explicit shared ownership, transfer, heap-copy installation, cancellation,
exactly-once manifest release, retirement, and every pre-publication terminal
needed by all durable subsystem holders. If Slice 5c selects attachment, it
separately supplies attach, retain, receiver-exit cleanup, and attached
retirement after its complete tracing, quiescence, reuse, current-main layout,
and density proofs. C2 may tune sharing, integration, segment adoption,
chunking, and placement behind counters, but no correctness carrier or
detached family waits for it.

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

The sequence below records the historical precursor and direct-cutover review
plan. Its feature-on controls and private-only observations describe those
packet boundaries. The ordinary product now uses B5, complete word holders,
canonical Fragments, and the selected RootInventory; no selector or old control
remains live. Unique proof laws and experiment links remain applicable.

The first vertical migrates the complete interpreter execution-storage slice,
all arbitrary-term holders, and the cons and tuple allocation families
together. Cons already exercises moving cells; tuples introduce a
variable-sized header and interior term slots; and nested lists and tuples
exercise sharing, roots, messages, literals, and Rust structural projection.
Every other valid family gains its exact flat form or named owner descriptor
before the cut because any holder can contain an edge to that family.

That closure includes the complete `fragment-v1` correctness path. No valid
graph can fall back to graph-shaped `OffHeapTerm` merely because it reaches a
literal, public, host, message, thread, scheduler, VM, spawn, distribution,
ETF, timer, scheduler-I/O, ETS, persistent-term, port, socket, native-inbox,
resource, configuration, tracing, registry, operand, metadata, debugger,
loader, or code-server boundary. Slice 5b builds, seals, moves, shares where
the boundary requires it, and consumingly retires an exact Fragment or named
owner at each such boundary. Resident installation heap-copies. Slice 5c may
open zero-copy attachment only after selecting it and passing complete trace,
typed quiescence, receiver-exit cleanup, retirement, reuse, current-main
layout, and density proofs. C2 selects policy only.

Before the direct cut, the compile-time feature variant preserves the current
owning-word revision as evidence. The production switch deletes the runtime
representation selector. The selected build uses `ExecutionWord` in `ProcessHeap`,
`RootInventory`, interpreter X and Y banks, Y frames, exceptions, process
dictionary, pending runtime state, deferred builders, I/O options, and resident
inbox roots. Deferred families enter through owner-level descriptors. The
slice initially uses the safe `ProcessHeap` object-owner backend. All generated
native execution is disabled. The variant is mutually exclusive with the old
`unsafe-arena` implementation until that implementation is deleted in the
production switch. It does not branch per process and does not admit a legacy
tuple or cons descriptor.

### C1 RegionSet review slices

The RegionSet work is reviewed in five ordered slices. A later slice may be
prepared, but it cannot claim authority before its predecessors land.

1. `Contracts and layout proof` records current layouts, replacement
   arithmetic, compact coordinate bounds, and semantic ownership. It adds no
   production authority and mints no attachment capability.
2. `Fragment backing and root identity` introduces
   `FragmentBackingV1`, production `SealedFragmentSegment` with a
   retained O(1) exact-start and shape index, and opaque `RootId` within one
   move-only `RootGroup`. The entire group uses one backing and one retirement
   unit. This slice mints no attachment capability either.
3. `VM domain and publication ownership` introduces `TermDomainState` in
   `Environment` and non-cloneable scheduler term leases. Its cold publication
   guard was 5c candidate evidence and is deleted; 5b keeps lease, owner,
   scope, and terminal coordination without one.
4. `Term-only owner core, append-only attach, projection, and read scan`
   built one private move-only owner with fixed prototype process spaces and
   lazy paged cold slots, plus a guarded attachment transaction, occupied
   state, receipt, and attached capability. None of it defined a 5b slot,
   clock, guard, or reference, and all of it is now deleted; repository
   history retains the evidence. The selected coallocated B5 owner in
   `region_set/storage.rs` supersedes it. Atomic `ProcessHeap` replacement
   stays in 5b.
5. `Production scan and reuse convergence` is split again at review. Slice 5a
   first installs the representation-neutral category seal, then binds it to
   owner-qualified `ExecutionWord` slots. Both packets are complete. Slice 5b
   atomically replaces
   `LegacyRootsetAdapter`, safe young and old vectors, old `HeapRegions`,
   parallel manifest storage, every reachable holder and interior, and the
   heap-only resident mailbox value. Runtime and public installation use heap
   copy throughout 5b and cannot mint or use `AttachedFragment`. Slice 5b
   includes the complete major or explicit full trace needed for descriptor
   retirement and reuse. If 5c selects attachment, it extends that trace with
   typed quiescence, receiver-exit cleanup, attachment retirement and reuse,
   and density evidence before opening public and inbox zero-copy attachment.
   Slice 5b holder correctness is already complete before that independent
   opening.

Slices 1 through 4 were implemented under the historical
`term-heap-kernel-migration` selector. That selector is deleted; the ordinary
runtime uses the sole coallocated B5 RegionSet. The retained precursor notes
below describe the original proof progression, not a selectable runtime.
The current VM identity runtime-owner group permits exactly one private domain
claim and returns its first non-cloneable scheduler lease atomically. Primary
assembly moves the unique owner into shared `Environment`; every successfully
constructed sibling acquires one fresh lease. Clones and independently
acquired runtime owners cannot claim another domain. The environment's
VM-wide shutdown authority idempotently and nonblockingly seals new lease,
owner, scope, and descriptor-slot admission. Scheduler-local drain does not
originate that shared transition. The implemented proof-only guard borrows its
lease and the exclusive target witness, is `!Send + !Sync`, and validates a
target-owned claim against the marker's exact weak domain,
`RegionOwnerGeneration`, and `TermScopeEpoch`. That guard is historical 5c
candidate evidence and does not enter production 5b. Only a lease mints the
private marker, and only exclusive mutable marker access advances its checked,
nonwrapping epoch or derives the witness. Each scheduler's term lease follows
all local state in drop order and immediately precedes identity runtime
ownership. The final lease terminalizes exactly once
before final identity ownership retires, and a retained environment or
identity handle cannot reopen the domain. The witness belongs to the Slice 4
owner core, which remains neither process storage nor a production publication
target.

The historical Slice 4 precursor joined that marker with two caller-completed
direct-space prototypes and one cold directory as a single `Send + !Sync`,
non-cloneable owner. Stable boxed word storage and a replaceable dense-byte prototype index provide O(1)
range, alignment, exact-start, and shape validation across the fixed young and
old domains. Validation performs no directory, domain, lock, atomic, reference
count, allocation, counter, or observer work. Empty spaces and an empty cold
directory request zero backing allocations. Page capacity has no default and
is supplied as an explicit nonzero prototype input. Slot and attachment-
generation cursors in this proof are separate, checked, nonwrapping state
machines. They are not the 5b clock schema.

The completed proof-only 4b transaction constructs one occupied Fragment state and keeps
the next per-slot generation in that state. Its payload solely owns the sealed
backing, attached manifest, root group, and Fragment identity. Failed
preparation retires the candidate once and advances no slot or generation
clock. Success publishes the complete state before committing its cursor or
returning a capability. The live guard's postpublication release cannot panic.
Normal guard counters remain exact; detected telemetry corruption or mutex
poison is sticky inconclusive and cannot support exact conservation claims.
Private proof projection validates target receipt, slot,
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
- give every shared legacy interior an exact Fragment or named owner scanner
  that exposes pointers for rewriting; missing coverage blocks the cut; and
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
descriptor generation. Production 5b instead requires RegionSet owner
generation, scope epoch, and neutral `DescriptorSlotGeneration`; the Slice 4
attachment clock does not supply that third authority. The production
scheduler now supplies one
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
now consumes that proof for the closed local scanner families. It joins exact
VM identity, a VM-wide nonwrapping owner generation, and a real validated
external manifest, then implements consuming `Building` and `SealedUnique`
ownership. A nonempty manifest containing Binary, Resource, and/or MagicRef
entries may
enter shared ownership or the
private heap-copy transit. The historical empty-manifest attachment branch,
its destination admission, its pre-install candidate, and Slice 4's guarded
occupied state and private handle are deleted. They never defined 5b
`DescriptorSlotGeneration`, attachment occupancy, publication authority, or a
receipt, and the attachment item remains unselected until fresh current-main
evidence closes 5c.

The selected B5 storage kernel retains one closed term-family admission table
and the `owner-descriptor-v1` code mapping. The temporary owning-Term
[family bridge](../../perf/experiments/term-heap-family-bridge.md), including
its classifier, child-slot visitor, marker traits, and branded wrappers, is
deleted. No current process or Fragment path can acquire authority through
that adapter.

### V1a: atomic interpreter list and tuple kernel

The holder and heap-only resident-mailbox conversion is C1 Slice 5b, after the
full-scan adapter in 5a. It closes holder correctness completely. Slice 5c is a
separate attachment authority opening. Implement flat cons cells and tuple
headers in logical-size heap blocks. Move
every interpreter and process holder named above to the private execution word
in the same functional slice. Route real constructors, projections, equality,
ordering, hashing, formatting, matching, ETF, copying, and non-native boundary
paths through the new family. Implement heap-only minor, major, and full
relocation with exact root and interior rewrites in 5b. If 5c selects
attachment, it supplies the complete attachment-aware major or explicit full
trace and quiescence proof.

Install the separated resident and immutable descriptor child owners in the
same slice. Fun, flat-map, and native-record descriptors expose their
family-specific ordered children.
The detached `HamtDescriptor` uses `PersistentMapStore`, whose keys, values,
routing state, bounded cursors, and ordered materializations contain only
`PersistentRoot` handles or stable positions. Its purpose-private unpublished
Hybrid peer adds a resident origin overlay whose key and value words remain in
separately traced descriptors; it does not put execution words into the Store.
No descriptor may use `Term`, `OffHeapTerm`, an untyped payload, or a raw
process pointer, and default iteration may not retain an O(n) snapshot.
Private whole-Store comparison borrows two ordered schedules through the same
VM scope and retains neither schedule nor root after the call.

Complete the Fragment authority from the slices 2 through 4 precursors in that
same holder conversion: `Building`, `SealedUnique`, explicit shared ownership
where required, heap-copy installation, cancellation, manifest release, and
retirement. No runtime or public 5b path can mint or use `AttachedFragment`. The versioned state machine and manifest tests also prove
that the final `SharedImmutable` capability releases the backing manifest
exactly once. Every literal, public and host call, process message,
cross-scheduler and cross-thread handoff, cross-VM transfer, and durable
subsystem holder uses that authority, canonical Fragment, or an exact named
owner, then copies into heap storage when the destination is resident. Missing
family or scanner coverage blocks the 5b cut; a valid graph cannot be rejected
or routed through the old detached owner.

Convert all term-bearing signal, staging, cross-scheduler, token, and reply
records to `DetachedTerm` as one exhaustive change. Drain through
`TermBuilder` into the heap-only resident mailbox value. Slice 5b has no
`AttachedFragment` arm.
Convert `TrapFuture` to the one-arm `ResumeRecipe` completion, carrying owned
values inside a recipe where needed. Convert mailbox wake to
`MailboxResumeRecipe` and delete their raw-term constructors. Keep yielding and
deferred-builder continuations resident. The interpreter slab counts and scans
occupied yielding words behind `YieldingRootId`; deferred builders retain their
exact execution-word root counts and scans. Convert `FiberPark::MultiCall`
replies and server-down reasons to `DetachedTerm`, and convert `FiberDeliver`
eval return, reason, and stacktrace fields to exact owned completion values
with the terminal rules above.

If Slice 5c selects attachment, it extends the complete major or explicit full
trace with typed quiescence, receiver-exit cleanup, attachment retirement and
reuse, and density evidence. Only after those proofs pass may runtime and
public builders mint `AttachedFragment` or install the selected attached
resident-mailbox form.

All native execution remains disabled in the feature-on build. Opcode-family
filtering is insufficient because arbitrary arguments, literals, helpers,
exceptions, and returns can carry migrated words. Unsupported compound values
cross only through explicit owner descriptors. Counters must show that
execution-word movement and migrated cons or tuple storage perform no
per-object `Rc` or `Arc` allocation, box-ledger insertion, destructor scan,
owner lookup, or family dispatch. Owner operations for each remaining
descriptor are reported separately.

### V2: optimize Fragment policy

Slice 5b has already applied canonical Fragment or exact named ownership to
every holder and deleted graph-shaped runtime `OffHeapTerm`. V2 measures and
tunes sharing, integration, adoption, chunking, and placement without changing
that correctness law or converting another holder.

Preserve same-scheduler, cross-scheduler, on-heap, and off-heap mailbox
behavior, selective-receive ordering, and escaped nested subterms. Add shared
immutable ownership, exact integration, segment construction, and adoption
only after root, manifest, retention, and density counters select those
policies. Heap-copy installation remains the V1a baseline. Attachment
retention becomes a policy candidate only if 5c selects its schema.

### V3: safe production proof and deletion

Run the proof matrix below against the safe replacement with forced collection,
real `.beam` fixtures, OTP differentials, process-density rows, and
load-tolerant counters. Compare the pre-cut production control, the safe
replacement, and pinned OTP where the metric is meaningfully comparable.

The required density and full-collection packet includes 10K-process and
100K-process rows
for empty, immediate-only, one-cons, one-tuple, mailbox-fragment, transient-peak,
and post-shrink states. It records live, retained, reserved, and peak bytes for
minor, major, and full collection, including simultaneous from-space, to-space,
manifests, and external owners. The packet compares the old control, the new
safe backend, and pinned OTP where the host can run the row. Attachment bytes
enter only if a later 5c packet opens that authority.

If the vertical clears the gates, record its production status in the
governing ADRs, delete the legacy cons and tuple paths and old arena, make the
non-owning tags unconditional, and delete the temporary representation feature
in the same migration series. Other families retain explicit owner
descriptors. If the vertical hits a stop condition, retain the fixtures and
counters, revise the failed component only, and keep the current production
representation until the revised safe vertical passes.

### V4: native admission

RA-6 supplies statepoint descriptors and exact root maps for arbitrary live
arguments, literals, helper calls, exceptions, spills, and returns. Only then
does the selected kernel re-enable JIT or AOT execution. Admission is proven
at the VM entry boundary and every side exit; it is never inferred from the
absence of list or tuple opcodes in a function.

## Root, rewrite, and manifest authorities

These are correctness authorities, not interchangeable helper APIs.

### Root authority

The current running authority is production `RunLease`, lending the exact
process, task, heap, and complete `RootInventory` split. The old compatibility
grant, `LegacyRootsetAdapter`, and owning-term root visitor are deleted. Their
precursor descriptions below preserve proof history, not an alternate mint.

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
an interior. That owner is the actual eight-byte B5 allocation handle used by
stopped collection, not the historical attachment carrier. Its empty proof
allocation is the 32-byte B5 header. Construction rejects term-domain clock or
lifecycle refusal, allocation failure, and fixed-layout inconsistency before
the callback, without relabeling allocation failure.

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

The inventory covers, where applicable:

- the full allocated X-register bank and Y stack for a running selected
  process;
- process dictionary keys and values;
- current exception reason, trace, and caught stacktrace;
- pending apply targets, BIF continuations, and yielding runtime state;
- deferred term builders, pending dictionary writes, and I/O options;
- every selected mailbox term and any heap-bearing receive marker or token;
- detached distribution and timer payload ownership boundaries;
- public call root slots and call-fragment result roots;
- any 5c-selected attached-fragment root words and qualified owner tickets; and
- later interpreter spills and JIT or AOT statepoint slots.

Identity-only and detached fields that cannot hold a process-heap reference
are classified in the same schema with sealed, owner-minted zero authorities,
not by a second handwritten list. A lifecycle state that makes a root class
impossible carries an executable assertion. The current lifecycle matrix is:

| Scope | X roots | Y roots | Additional interpreter roots |
| --- | --- | --- | --- |
| Running | Full allocated X bank | Full allocated Y stack | Dictionary, caught stacktrace, exception, pending exception trace, pending apply, yielding BIF |
| `hibernate/0` | X0 exactly | Full retained Y stack | Dictionary, caught stacktrace, pending apply |
| `hibernate/3` | Replacement MFA arity exactly | None | Dictionary and caught stacktrace |
| Taskless | None by type | None by type | None by type; collection also requires proof that no opaque Rust host or native fiber owns the process |

Every scope then adds the shared process roots: the active sequential-trace
label, selected inbox message and token slots, deferred builders, pending
dictionary writes, and I/O options. The selected inbox uses those same slots
for both message-queue modes; its verified message and live label subrange
drives semantic accounting exclusion without leaving collection. Legacy
off-heap inbox fragments, signals, distribution queues, monitor tags, and
timer payloads remain detached and are classified without traversal.

The running selected row is deliberately conservative because RegionSet
collection moves terms and retires the replaced owner. DREAM cannot currently
recover an exact live X or latent Y extent at every arbitrary slot boundary.
Rooting the complete allocated banks may retain dead values for another
collection, but it prevents any stale execution word from naming the retired
owner. The default non-selected structural-snapshot collector keeps its
recorded live-X hint and current-Y-plus-catch extent because it does not move
these execution words through RegionSet. Narrowing selected roots remains a
reversible performance lever only after an independent, sound liveness source
and moving-root evidence replace this conservative contract.

`ProcessImpl`, `Task`, `Process`,
`ProcessFlags`, `ProcessRareState`, `Inbox`, `ProcessState`, `ResidentBody`,
`ResidentStore`, and `TimerWheel` all use exhaustive patterns without `..`;
nested retained record proofs extend that compile-time tripwire to distribution
and timer entries.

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
supplies an exact O(1) selected root count packed into its existing
message-count word, which reserves a large mailbox once without growing the
hot process record. Message roots fill that aggregate range from the front and
label roots from the back; one label-range reversal preserves order without a
second inbox scan. The complete inventory also verifies that aggregate as the
contiguous range used for off-heap semantic attribution. Neither path clones
term owners merely to describe roots. Typed zero authorities remain alive
beside the slots through collection.

C1 slice 5a establishes the representation-neutral full-scan seal, closed
category dispositions, and its owner-bound `ExecutionWord` admission. Neither
packet claims a complete runtime trace or retirement authority. Slice 5b
consumes the completed adapter for heap-only collection and holder conversion.
It wires the complete major or explicit full trace over every declared root,
every reachable direct interior, all resident descriptor children, and dynamic
native statepoints. That trace produces completion for one stopped owner
generation, scope epoch, and each visited `DescriptorSlotGeneration` before
descriptor retirement or reuse. If 5c selects attachment, it extends the trace
over attached handles, `RootGroup` entries, and manifest descriptor edges, then
combines that completion with consuming quiescence before attached retirement
or reuse. A minor trace, counter total, or best-effort repository walk is not
sufficient.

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
| `Boxed::{Map, HamtMap}` | Structurally sealed flat-map and topology-neutral raw-HAMT pair words copy through one semantic schedule into canonical-at-build descriptor children; detached HAMT descriptor owns `Arc<PersistentMapStore>` with immediate, Fragment map carriers, or direct same-VM nested-Store roots | Delete the flat-map descriptor and shared `Term` keys, values, snapshots, caches, and recursive detachment when retained-lifecycle input, the production `HamtMapStorage` source-node adapter, public hashes and ordering, attached reads, production holders, and cross-VM rebuilding pass |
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
- every occupied yielding slab slot and every deferred-builder term field
  appears in its exact immutable count and complete mutable `RootInventory`
  enumeration.

No reachable runtime `OffHeapTerm` use survives the Slice 5b deletion gate.
Public boundary values use `OwnedTerm`; VM holders use `ExecutionWord`,
canonical Fragment, or an exact named owner. C2 cannot retain or recreate the
generic type or conversion.

## Memory and VM-count consequences

### Process density

Measurements below belong to their named historical packet boundaries. They
are not fresh ordinary-product baselines. Current density and retained-memory
acceptance must use the selected heap-only owner and complete durable holders.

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
`ProcessHeap` and `Process` sizes as 112 and 800 bytes. With `unsafe-arena`
they are 120 and 808 bytes. Replacement arithmetic retains 64 bytes of current
heap policy, including all five binary virtual-heap words: one lazy owner
handle gives a 72-byte heap and 760-byte process in both controls; model
48-byte and 64-byte inline owners give 112-byte and 128-byte heaps and 800-byte
and 816-byte processes. These figures prove replacement cost, not additive
sidecar cost, and do not freeze the final owner layout. The selected
ProcessHeap now owns the five binary-vheap words as one private value and
settles them with each authoritative B5 publication and collection.

Before the independent Slice 5c mailbox integration, measure an empty owner, a
single-root backing, a tiny cons and tuple backing, the first attachment and
descriptor pages, the existing heap-only resident entry, and the candidate
attached entry. Report physical bytes and pointer indirections. This gate
decides whether to open attachment plus its placement and tiny backing layout
without weakening the semantic owner contract. It does not change the
heap-only Slice 5b schema.

The production-cut packet measures resident-memory slope for stopped processes at
empty, immediate-only, one-cons, one-tuple, shallow-mailbox, and post-peak-shrink
states. It includes 10K and 100K process rows where the host permits them.
Report physical capacity and external manifest bytes separately from logical
live words. Compare current DREAM, the safe new-word backend, and pinned OTP;
do not infer density from `size_of` alone.

The packet also measures large and nested HAMTs and increasing signal and
mailbox backlog depths. It reports descriptor-registry entries, capacity, and
bytes; resident child words and immutable child ranges; persistent-store HAMT
nodes and bytes; root handles; Fragment backing live, capacity, and retained
bytes; routing state, bounded-cursor, ordered-materialization, and cache bytes;
and `Arc` clone, drop, and strong-owner operations. Shared backing is counted
once physically and again only as a separately labelled logical edge.

Queued accounting separates inline and Fragment-backed `DetachedTerm` entries,
queue capacity, retained Fragment and manifest bytes, and drain or retirement
work. A future 5c packet additionally reports attached roots and attachment-
table entries and capacity if it selects that schema. Parked accounting
reports resume-recipe count, captured plain-data bytes, detached resources and
bytes, builder acquisitions, transfers, rollbacks, releases, and terminal
consume or drop outcomes. Deep-backlog tests drain, cancel, and kill owners so
retained memory and outstanding leases return to the expected floor.

The historical physical resident-mailbox packet measured an old direct
heap-or-attached candidate at 16 bytes and its old complete common entry at 32
bytes with zero pointer indirections and placement allocations. Those
pinned-toolchain results are 5c candidate evidence only. They select no current
schema, size bound, locator, generation, or indirection budget, and the old
proof-only handle is not a 5b receipt. Slice 5c must rerun the packet against
current main before selecting any such contract. See the
[resident mailbox layout packet](../../perf/experiments/term-resident-mailbox-layout.md).

A fresh 5c packet must force major and explicit full collections after low
survival, high survival, candidate attachment retention, and a transient peak.
It reports live and retained bytes before and after collection, reserved
capacity, maximum simultaneous from-space and to-space bytes, Fragment and
manifest bytes, and the post-shrink floor. This accounting is a required 5c
selection gate even if allocator and promotion tuning continues afterward.

### One or two VMs

The common embedding case must not pay for hypothetical many-VM support. A
process word carries no VM pointer and does no global VM lookup. The execution
boundary already supplies `VmTermContext`, `RegionSetOwner`, and the exclusive
authority while running; after C3 that authority is `RunLease`. A fragment or
literal lookup touches a cold descriptor slot only after the external tag
selects that path.

### Many VMs

Each VM owns semantic identity tables and literal generations. Each process
owns only cold descriptors it actually uses, plus any attachments selected in
5c. Sharing immutable binary bytes or a resource payload is allowed when its
contract is VM-independent, but sharing a semantic term owner does not merge
VM domains.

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
- queued inline and Fragment-backed `DetachedTerm` values and queue capacity;
  plus, if 5c selects attachment, attachment-table entries and bytes, attached
  roots, and retained backing and manifest bytes;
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

During the cutover, every row runs against the new safe build and the current
production control. Rows with BEAM-observable behavior also run against the
`mise.toml`-pinned OTP using real `.beam` fixtures. A later unsafe continuation
packet reruns applicable rows against this safe production oracle.

| Area | Required cases | Proof |
| --- | --- | --- |
| Word encoding | Every process immediate, direct address, external slot, header, forwarding state, maximum offset, stale safe process-block generation, stale surrogate table generation, stale surrogate global replacement epoch, malformed word, and every Fragment immediate, local edge, forbidden process or control state, and malformed segment | V0 layout assertions; `Copy`, no-drop, inert-word `Send + Sync`, movable proof-owner `Send + !Sync`, and proof scope `!Send + !Sync` checks; property round trips; invalid-word rejection; cross-type compile rejection; and Miri where applicable |
| RegionSet layout and clocks | Default and `unsafe-arena` current layouts; B5 replacement; empty, single-root, and tiny tuple or cons backing; descriptor pages; independently stale owner generation, scope epoch, and `DescriptorSlotGeneration`; independent owner, scope, and slot exhaustion | ADR 0049 selects coallocated B5; the rejected implementation and tournament scaffolding are deleted. The production proof covers checked layout, zero empty backing, direct-path isolation, qualified descriptor payload and reference publication, stale three-clock rejection, relocation, rollback, and 10K and 100K density. Slice 4 attachment clocks, receipts, and layouts are historical 5c candidate evidence only. The old mailbox packet likewise selects no current schema or bound. No additive sidecar or rare-state, scheduler, or PID-table owner is allowed. |
| List and tuple behavior | Empty, proper, improper, deep, wide, nested, shared subterms, aliases, and cycles where a supported external type permits them | OTP differential for equality, exact equality, ordering, hashing, formatting, matching, and ETF round trips |
| Family descriptors | Separate resident and immutable child owners; Fragment and literal ranges; fun environment, flat-map pairs, and native-record fields; malformed bounds and owner generations | Exact slot-count and one-visit tests, immutable-range seal and owner-co-location validation, auto-trait compile tests, registry and child capacity accounting, and compile or repository proof that no descriptor contains `Term`, `OffHeapTerm`, `Any`, or a direct process pointer |
| Persistent HAMT store | Immediate and compound roots, numeric type and signed-zero keys, lexical atom keys, invalid nonfinite floats, direct nested Store DAGs, structurally sealed Fragment flat-map and raw-HAMT pair carriers in arbitrary enumeration order, mixed representation and deep compound maps, synthetic cycle detection, routing collisions, every duplicate policy, immutable updates, repeated replacement of large values under a retained key, same-domain reuse, returned compound values, malformed and duplicate raw-HAMT carriers, and cross-VM key collapse | Exact map-key equality, map comparison, routing and public hashes, Current-Term and direct-Store parity, selected-key schedule pruning and no-growth latch, bounded properties, 10K iterative Fragment-map semantics and B5 copy, unspecified default iteration with a bounded cursor, ordered materialization, transitive Store/HAMT/Fragment census, 40-byte root and 88-byte entry layout, transient Store and Fragment edge accounting, structural sharing, iterative final retirement, independent old-value backing and manifest retirement, destination rebuilding, atomic failure, and no-whole-map-rebuild counters |
| Minor collection | Collection after every allocation point with roots in X, Y, dictionary, mailbox, exception state, and pending runtime state | Forced-GC fixtures plus exact root and rewrite counters |
| Major and full collection | Young and old sharing, dead old objects, old-to-young edges, repeated minors, low and high survival, any 5c-selected attachments, transient peak, and post-peak shrink | Forced-GC fixtures, remembered-edge assertions, live, retained, reserved, and simultaneous from-space plus to-space peak accounting, and pause distributions |
| Lifecycle roots | Exception raise and catch, stacktrace, hibernate, yielding BIF, pending apply, deferred builder, dictionary write, I/O options, timer, and distribution state | One root-inventory fixture per state and OTP behavior where observable |
| Mailbox | Same and cross scheduler, on-heap and off-heap mode, sender retains or consumes, selective receive skips and removes, escaped nested subterm, deep backlog, receiver exit, and kill during transfer | 5b ordering differentials, copy counters, a compile or type proof that only the heap value exists, and a fresh heap-only resident-entry measurement with no inherited two-arm bound; 5c reruns current-main layout before selecting any attachment schema, size, or indirection bound, then adds retention, cleanup, owner-state, and leak evidence if selected |
| Signal carrier | Every term-bearing signal, staging, token, cross-scheduler, reply-cell, fiber multi-call, and fiber eval-completion arm; identity-only fields; priority; deep backlog; cancellation; owner death; migration flush | Exhaustive constructor and pattern checks, one producer queue, 5b unique-owner and heap-copy assertions, terminal conservation, and zero V1a `OffHeapTerm` or ownership-Boolean fields; if selected, 5c attachment-retention assertions |
| Fragment structural seal | Empty root table; exact and repeated typed roots; boxed and cons shape mismatch; even, empty, large, and malformed odd flat-map fields; unsorted dense segments; duplicate and missing segment IDs; single and multi-segment graphs; shared diamonds; orphan objects; self, same-segment, and cross-segment cycles; capacity slack; forged payload headers and cons interiors; canonical finite floats and bignums; every unsupported object kind; malformed word, extent, overlap, gap, and edge; and native-stack-depth chains | Consuming success and rejection tests; exact FlatMap pair-count and physical-order projection without semantic-order authority; packed-root layout and cross-type privacy proofs; exact `O(S + W + E + R)` work and temporary-byte counters; exact two-bit retained start-index capacity; O(1) start-kind-first shape validation; report separation; complete root-union visit equality; exact signed-zero bits; nonfinite, zero-limb, high-zero, invalid-sign, and noncanonical i61 bignum rejection; zero retained temporary metadata; zero payload copies and swizzles; and structural cleanup without Fragment or manifest authority |
| Fragment lifecycle | 5b build, seal, unique and explicit shared ownership, transfer, heap-copy installation, cancellation, exactly-once manifest release, retirement, allocation failure, and rejected send across every durable holder; possible 5c zero-copy attach; later C2 share, integrate, adopt, chunk, and place policies | 5b state-machine, auto-trait, heap-copy-only, shared-final-owner, manifest, and full-holder tests; if 5c selects attachment, its packet first selects a current-main schema and then proves any retained segment, one-backing `RootGroup`, complete occupancy publication extending `DescriptorSlotGeneration`, and manifest accounting law; later exact policy and integration root rewrites |
| Attachment retirement and reuse | If selected in 5c: full roots, reachable process interiors, descriptor children, attached handles, manifests, native statepoints, receiver exit, stale owner, stale scope, and stale slot generations | Typed major or explicit full-trace completion followed by consuming quiescence, receiver-exit cleanup, density evidence, retirement, and reuse; no minor-scan, counter-only, or best-effort reuse proof; nonwrapping exhaustion terminals |
| Literals and code | Nested literal subterms, module reload, old-generation purge, exact generation pin, and stale ticket | Differential behavior, generation assertions, and zero premature release |
| Binaries and resources | Heap binary descriptor, shared bytes, sub-binary, resource and magic payload, success, panic, partial build, integration, and receiver exit | Manifest acquire/transfer/release counters plus destructor-once assertions |
| Rust borrow | Decode borrowed list and tuple, allocate with no borrow, allocate with a structural borrow, return nested subterm, badarg, panic, and collection requested while frozen | Compile-fail lifetime tests, call-fragment counters, thaw-time GC, and no stale projection |
| Async and dirty work | Attempted borrowed escape, owned value inside a resume recipe, plain-data or detached-resource recipe, dirty thread transfer, cancellation, process exit, result or exception return, mailbox message, timeout, interruption, await install failure, builder failure, and dynamic reentry with stale epochs | Compile-fail rejection of scoped handle and mutation-authority capture, repository proof that no completion interface accepts or projects an inert word, typed runtime rejection, exactly-once recipe and owned-graph retirement, zero process-word-root mailbox await with exact recipe ownership, builder rollback and lease conservation, exact occupied yielding-slab and deferred-builder scans, ownership accounting, and scheduler liveness |
| Cross-VM | Same semantic value in distinct VMs, local PID and reference, literal-backed term, detached term, shared binary, invalid destination, and stale VM identity | Equality and wire differentials, explicit classification, and copy/context counters |
| Native boundary | All generated native execution rejected in the initial build; later arbitrary inputs, literals, helpers, exceptions, returns, live registers, spills, and side exits at every statepoint | VM admission assertions first, then RA-6 root-map verification and interpreter differential |
| Density | Empty, immediate-only, one cons, one tuple, mailbox fragment, large and nested HAMTs, deep signal and mailbox backlogs, resume recipes, many small live objects, large transient peak, and shrink at 10K and 100K processes | PSS slope; descriptor, HAMT, Fragment, queue, recipe, heap, and manifest counters; the 5b heap-only mailbox-entry bound; old control and safe new-word comparison; and pinned OTP reference. Later 5c or unsafe packets add only their own selected comparison. |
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
  cursors, ordered materializations, possible future attachment tables, queued
  detached carriers, or resume recipes
  retain unbounded or unaccounted capacity, or shared backing is double-counted;
- 5c selects attachment but its fresh packet cannot justify current-main
  mailbox size, indirection, placement-allocation, and retention bounds, or
  deep signal and mailbox backlogs plus large nested HAMTs do not return to
  their measured retention floor after drain or owner death;
- cross-VM transfer can reinterpret local identities or storage under the wrong
  context;
- the temporary bridge grows beyond its scheduled family or becomes a general
  runtime adapter;
- a build can activate the old and new unsafe heap authorities together, or the
  safe reference backend diverges in word encoding or public semantics;
- generated code needs a helper or state materialization for every ordinary
  projection after statepoints are introduced; or
- the safe production collector cannot meet the hard correctness, density, or
  resource bounds after reasonable implementation repair.

A stop does not automatically select the old design. Preserve the failing real
fixture and counters, identify which contract component failed, and compare the
minimum alternatives against that production case. Reopen moving versus
non-moving only if compacting rewrite or pause costs dominate after policy
tuning, or if the Rust borrow contract cannot be implemented with bounded call
fragments. Do not reopen it merely because a first growth table or promotion
age is poor.

## Blocking facts and migration measurements

The constructor and V0 subsections below preserve historical prerequisites and
packet evidence. They are not a current-source blocker list. The ordinary B5
owner, Fragment installers, public facade, literal activation, and complete
RootInventory consumers are production. Integrated validation remains open;
the production cutover inventory carries the current closure obligations.

The distinction below prevents both premature coding and endless tournament
work.

### Facts that block the first constructor change

- The `region-set-v1` contract and layout proof is frozen without production
  authority. `FragmentBackingV1`, retained segment exact-start indexes,
  and the complete move-only `RootGroup` are implemented inside the private
  unique Fragment lifecycle. The private term-domain lifetime, typed clocks,
  lease accounting, nonblocking admission seal, exclusive target witness, and
  term-only `RegionSetOwner` are implemented. The owner core has
  two stable direct spaces, an O(1) replaceable start-index prototype, and a
  lazy cold directory that requests no empty backing. Its private guarded
  append-only installer, nonowning capability, borrowed projection, and
  immediate tuple-and-cons scan are complete. It has no public projection or
  `ProcessHeap` embedding. The representation-neutral full-scan seal is
  complete, as is its owner-bound `ExecutionWord` adapter. ADR 0049 adjudicates
  the historical storage comparison, selects B5 as the sole 64-bit production
  representation, and deletes the rejected implementation and tournament
  surface. Its private selected precursor now supplies checked fresh
  and spare-capacity layout plus consuming stopped growth for tuple and cons
  direct storage and exact big-int, float, ref, port, resource, pid, flat-map,
  native-record, and detached HAMT descriptors. Its exhaustive table gives each
  deferred family an exact dependency rejection. The admitted scanner handles
  mixed cycles and DAG aliases with checked bounded nonrecursive work, derives
  replacement pointers from live candidate provenance, preserves the three
  clocks, and leaves source owner projections and original roots unchanged on
  every pre-swap failure. The same owner now implements consuming stopped
  full-reachability collection over the admitted universe and alone backs the
  scheduler's shallow root-admission proof. Its inactive Fragment copy
  transaction installs the portable-immediate, tuple, cons, finite-float,
  canonical-bignum, VM-local Ref/Port/Pid, self-describing NativeRecord,
  structurally sealed flat-map, and validated Binary/BitBinary, Resource, and
  MagicRef cohort into a complete replacement B5 and
  rewrites an explicitly supplied root cohort. It has no production consumer
  or exhaustive `RootInventory` join. Unrestricted valid-graph and deferred
  family coverage, final density,
  and allocator evidence remain before the durable-owner proof can close. The
  maintained
  64-byte heap-policy model is a layout obligation only. The atomic heap-only
  5b holder conversion remains next; optional attachment remains separate later
  5c work.
- `region-set-v1`, `root-inventory-adapter-v1`, and the safe process-block
  backend have not yet replaced the proof-only owners, the `Term`-based
  `Rootset<'_>`, young and old vectors, old `HeapRegions`, and snapshot
  control.
- The proof-only structural seal is implemented and proves nonempty typed
  roots, dense normalized segment identity, exact object coverage, complete
  reachability, acyclicity, iterative bounded work, temporary-memory
  accounting, and zero payload copying. Its canonical backing prerequisite
  retains the two-bit O(1) start-kind index and full checked local locus while
  returning the 592-byte report separately from runtime backing.
- The first production-owner join now consumes that proof for tuple, cons,
  finite-float, canonical-bignum, VM-local `Ref`/`Port`/`Pid`, self-describing
  NativeRecord, structurally sealed flat-map, and private Binary/BitBinary,
  Resource, and MagicRef storage
  through `Building` and `SealedUnique`. A nonempty manifest containing Binary,
  Resource, and/or MagicRef entries may enter `SharedImmutableFragment` or the
  private heap-copy transit. The lifecycle supplies VM-wide owner generation
  uniqueness,
  an exact validated manifest, canonical backing and root identity, consuming
  terminals, registry-free lifecycle and retained-byte accounting,
  transactional shared-root publication, and final-owner shared retirement.
  Full `SegmentId` plus `WordOffset` identity governs that family-neutral
  backing carrier. It grants no identity projection or materialization
  authority. Selected finite-float, canonical-bignum, same-VM local identity,
  self-describing NativeRecord, structurally sealed flat-map, Binary, and
  BitBinary roots and descendants now project through the private
  allocation-free `PersistentRoot` semantic
  adapter while retaining that same Fragment cohort. The identity projection
  retains only numeric fields. The record projection exposes only canonical
  metadata and indexed values; the binary projection exposes only significant
  chunks and length. None creates an owner or cache.
  Production holders, complete typed scan, descriptor trace, retirement, and
  reuse remain blocking for 5b. Mailbox attachment remains a separate possible
  5c opening.
- Every deferred family needs a concrete `owner-descriptor-v1`; the current
  `LegacyProcessTerm` and `LegacyDetachedTerm` wrappers are classification
  evidence, not production descriptors. The private B5 precursor now proves
  resident flat-map and native-record child layouts plus the detached
  `PersistentMapStore` HAMT bridge and unpublished purpose-private Hybrid
  origin overlay. The store now admits same-VM local identity
  shells, joined local MagicRef shells, joined legacy Resource identities,
  Binary, BitBinary, NativeRecord, structurally sealed Fragment flat-map and
  topology-neutral raw-HAMT pair carriers, and direct same-VM nested Stores with
  pinned OTP semantics and recursively rejects
  a deferred descendant. Local MagicRefs reuse ordinary-reference
  semantics and retain
  their payload only through the Fragment manifest; the Store invokes no save
  or recovery. Resource equality uses exact Arc allocation identity and its
  private routing hash uses the strict-provenance address without retaining
  another edge. Ordinary External identities now join exact Fragment-manifest
  owners and B5 descriptors; external MagicRef provenance, the production
  `HamtMapStorage` adapter, production retained-map input adapter, and public,
  production, or cross-VM map boundaries must close before
  arbitrary nested values can cross.
  Persistent keys and independently replaceable
  values must use independently retireable Fragment backings and manifests.
- Private exact ref, port, and pid records now retain their concrete identity
  leases. One private `0x87` resource record retains the exact `ResourceRef`
  Arc identity, contains hostile final Drop, and never invokes explicit close.
  The private manifest-aware Store projection can now borrow this legacy
  identity, but the Resource Fragment source remains test-only and it stays
  outside 5c, production holders, and public root integration.
  Private immutable owners now cover Ordinary, NativeResource, frozen
  Writable, and Repacked binary storage, with windows, match contexts, and
  qualified lease accounting. Cross-owner
  destination-lease minting, production usage, remaining magic, identity,
  literal, and other holder or cross-owner adapters still have not joined
  Fragment storage and the consuming manifest nucleus.
- Every arbitrary-term interpreter holder named in the
  [holder inventory](execution-word-holder-inventory.md) must be ready to
  change in the same 5b holder slice.
- The exhaustive `DetachedTerm` signal conversion, closed resident mailbox
  form, owned payloads inside the one trap-resume recipe, and zero-root mailbox
  resume contract must replace their raw and procedural boundaries in that
  same 5b slice.
- At this historical precursor checkpoint, `FiberPark::MultiCall` replies and
  server-down reasons and `FiberDeliver` eval results retained `OffHeapTerm`.
  That carrier and its unfinished terminals are retired. Current retained
  replies use canonical `OwnedTerm` or `DetachedTerm` sources and consume the
  original resume recipe through the inventoried process roots.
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
  independent owner generation, scope epoch, or descriptor-slot generation.
  Production 5b supplies exactly those three distinct nonwrapping clocks and
  qualified stale descriptor rejection. Slice 4's slot, attachment-generation,
  receipt, and guard evidence remains historical input to 5c only.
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
- The selected B5 admission metadata exhaustively maps the closed logical term
  family set to direct storage or exact descriptor records. The former
  owning-Term classifier, child-slot visitor, marker traits, branded wrappers,
  and rejection vocabulary are deleted. The closed experiment record remains
  in the
  [legacy family bridge packet](../../perf/experiments/term-heap-family-bridge.md).
- Feature-on VM admission rejects the shared legacy owning-term ABI required by
  every dynamic JIT and retained AOT entry. Safe lowering and AOT object
  inspection remain available. The exact feature matrix and diagnostic checks
  live in the
  [build-authority packet](../../perf/experiments/term-heap-kernel-build-authority.md).

### Facts that block the safe production cut

- The required 10K and 100K process-density packet has not yet compared the old
  control, safe new-word backend, and pinned OTP.
- Descriptor, persistent HAMT, Fragment backing, cache/cursor, `Arc`, queued
  detached carrier, resume-recipe, large/nested-HAMT, and complete drain and
  post-owner-death accounting is not yet complete. Fresh heap-only 5b mailbox
  and current-holder accounting must prove that no attachment arm or table is
  present. Attached layout and table measurement belongs only to an optional
  5c continuation packet.
- Major and full collection do not yet have accepted live, retained, reserved,
  simultaneous-space peak, and post-shrink accounting.
- Safe collector property tests have not yet proved the word, root, manifest,
  public API, and BEAM behavior selected by this design.
- Every old cons and tuple constructor, owner, ledger, copier, and scanner seam
  has not yet been deleted.

RA-6 is not a safe-production-cut prerequisite while generated native
execution stays disabled. It is a hard prerequisite for re-enabling any JIT or
AOT entry.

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

The source authority is switched, but this condition is not an acceptance
declaration. Integrated validation remains open until the current candidate
passes its required behavioral, ownership, resource, failure, and deletion
gates. Generated execution and optional attachment remain deferred.

The migration contract is complete when every term family has one production
representation, every process heap edge is described by one collector layout,
every external edge is retained by one owner manifest, and every live term slot
is named by one root authority. Public Rust code sees branded borrows or owned
fragments, generated code sees direct process words plus explicit statepoints,
and VM multiplicity stays in semantic and attachment contexts rather than the
local projection hot path.

The safe collector is then the sole production collection algorithm. If a
later continuation packet admits a replacement unsafe peer, the two may differ
only in allocation and collection mechanics. They use the same non-owning
word, tags, headers, roots, manifests, public API, and BEAM semantics.
Safe-versus-unsafe property tests are algorithmic differential coverage, not a
permanent representation fork.

At that point the old owning-word clone and drop machinery, stable-box ledgers,
ambient allocation mode, bit-48 ownership flag, graph-shaped detached term,
and temporary representation controls no longer exist in production.
