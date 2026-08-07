# Term and heap kernel migration

## Status and decision

Status: selected migration contract. Build authority, the exact future word,
and the one-way legacy family bridge are mechanically proved. Production
implementation remains gated by the root-inventory, concrete external-lease,
and production safe-backend proofs named in this document.

This closes the physical-direction adjudication needed to begin the RA-1 and
RA-2 production vertical. It does not mark either plan lane complete.

DREAM should migrate to one 64-bit, copyable, non-owning execution word backed
by a compacting generational process heap, immutable transferable fragments,
and call-scoped Rust handles. Process-resident compound values use direct
addresses on the hot path. Attached fragments and exact-generation literals
use an owner-slot plus word-offset reference. Binaries, resources, and other
independently owned payloads remain external to the word heap and are retained
through an owner-level manifest.

That is the completed-kernel contract. The first cons and tuple vertical still
has legacy boxed tags whose words own `Box`, `Rc`, or `Arc` payloads. It uses an
explicit tag-specific clone, drop, and trace bridge until each remaining family
migrates. A new cons or tuple word is non-owning from its first implementation;
it never participates in per-node reference counting or destruction.

This selects a semantic and storage contract. The V0 representation proof now
freezes the exact tag, external-reference, object-header, legacy-descriptor,
and forwarding fields. It intentionally does not freeze the heap growth table,
promotion age, remembered-set representation, fragment integration threshold,
or allocator. Those remain policy parameters to measure in production-shaped
code.

The selection adjudicates these packets against the current production paths:

- [term address tournament](../../perf/experiments/term-address-tournament.md)
- [collector and root tournament](../../perf/experiments/term-collector-root-tournament.md)
- [fragment tournament](../../perf/experiments/term-fragment-tournament.md)
- [runtime authority protocols](../runtime-authority-protocols.md)
- [runtime architecture ceiling-removal plan](../../plans/runtime-architecture-ceiling-removal.md)

It is not an authorization to change production behavior without updating the
accepted ADRs that govern the affected implementation.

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

The scheduler now builds `Rootset`, currently a `Vec<&mut Term>`, through one
typed `RootInventory`. Running, `hibernate/0`, `hibernate/3`, and taskless
collection select lifecycle variants of the same schema. The schema performs
the X and Y immediate-word admission once before either collector adapter sees
a slot. Its mutable slots drive collection and the poison diagnostic. An
immutable exact-count plan covers every typed segment after the arena's
physical collection gate, or before the safe collector's snapshot prediction.
The adapter checks its one mutable enumeration against that plan before a
collector can move anything. Exhaustive owner splits on
the process, interpreter, scheduler task and pool, process table, inbox, and
timer wheel make a newly retained field fail to compile until it is classified.
The outer process kernel additionally checks its native-fiber and opaque
Rust-host registries before minting the execution-owner authority required by
a running or hibernating scope. The move-only authority retains shared borrows
of those registries until the typed scope consumes it. The same split returns the
process table as a disjoint mutable borrow, so registry mutation cannot make
the absence proof stale while collection rewrites process roots.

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
| Seal-time swizzle | Retain only as a bounded fallback | It is useful when neither sizing nor chunk-relative construction is possible, but it should not be the normal path. |
| Shared-fragment integration | Reject | Integration mutates ownership and rewrites roots. A shared owner must remain immutable until its last attachment retires. |
| Call-scoped root handles | Select | They are natural Rust, prevent escape, and hide execution words and storage tables from public code. |
| Global movement freeze for NIFs | Reject | Only the calling process heap is frozen. Other processes and scheduler threads continue normally. |
| Call-fragment allocation while borrowed | Select | It preserves structural borrows and matches OTP's established NIF environment strategy. |
| Universal object table or owner lookup | Reject on the process hot path | Process list and boxed projection must not add a table lookup, lock, refcount, or allocation. External-space resolution may consult the process's validated attachment table. |

## Selected kernel contract

### Execution word and access context

In the completed kernel, the execution word is exactly 64 bits, copyable, and
non-owning. Copy and drop do not retain, release, trace, or allocate. The word
encodes one of these semantic classes:

- an immediate value;
- a direct address to a process-heap cons cell or headered object;
- an external-space reference consisting logically of a validated owner slot
  and a word offset; or
- a reserved forwarding or internal non-value state that cannot escape the
  collector or interpreter boundary that owns it.

The exact partition is now one feature-gated authority in `dreamvm-term`:

| Bits `[2:0]` | Execution class | Payload |
| --- | --- | --- |
| `000` | Direct process boxed object | Complete eight-aligned address |
| `001` | Direct process cons | Complete eight-aligned address |
| `010` | Small integer | Signed i61 |
| `011` | Atom | Canonical 24-bit registry index, upper payload zero |
| `100` | External boxed object | 28-bit owner slot plus 33-bit word offset |
| `101` | External cons | 28-bit owner slot plus 33-bit word offset |
| `110` | Special | Exact nil or interpreter-private non-value code |
| `111` | Heap control | Never an execution value |

```text
migration-word-primary-v1: 000=direct-boxed,001=direct-cons,010=i61,011=atom24,100=external-boxed,101=external-cons,110=special,111=heap-control
migration-word-external-v1: owner-slot=28,word-offset=33,generation=scope-u64
migration-word-header-v1: control=3,kind=8,payload-words=50
migration-word-kinds-v1: future=01:tuple,02:float,03:big-int,04:ref,05:magic-ref,06:fun,07:port,08:resource,09:pid,0a:flat-map,0b:hamt-map,0c:binary,0d:bit-binary,0e:match-context,0f:native-record; legacy=80:cons,81:big-int,82:float,83:ref,84:magic-ref,85:fun,86:port,87:resource,88:pid,89:tuple,8a:flat-map,8b:hamt-map,8c:binary,8d:bit-binary,8e:match-context,8f:native-record
```

Heap-control bits `[5:3]` select header, forwarding, uninitialized, or free.
Headers use bits `[13:6]` for the exact kind and `[63:14]` for a 50-bit
payload-word count. The maximum object including its header is `2^50` words,
which is the existing `2^53`-byte 64-bit heap ceiling. Forwarding offsets are
also restricted to 50 bits and then checked against actual to-space.
Transitional descriptor kinds `0x80..=0x8f` each contain exactly one opaque
current owning `Term` word after their header. There is no generic legacy kind
that can hide which family still owes clone, drop, trace, or manifest work.

Direct encoding records the pointer address with Rust's strict-provenance
`addr` operation. It does not expose allocation provenance. An owner-minted,
lifetime-branded process scope first validates the address against an exact
object start in a live block and then derives the pointer from that block's
base with `with_addr`. Structural word decoding alone can never dereference.
All address bits, including bit 48 and every higher bit, remain payload.

The external field admits slots `1..=268435455` and offsets
`0..=8589934591`, or 64 GiB per owner segment. Concrete owner generation,
attachment-table generation, and replacement epoch are full-width nonzero
`u64` authority values outside the hot word. They never wrap. A stale ticket
fails before slot access. Slot reuse is sound only after a complete stopped
root, manifest, and interior-edge scan proves no old word survives.

The selected migration feature is explicitly a 64-bit pointer contract.
Selecting it on another pointer width fails with one feature-scoped diagnostic.
The current default representation and default target support are unchanged;
DREAM does not grow a second migration encoding for a narrower host.

`VmTermContext` and `RegionSet` remain distinct:

- `VmTermContext` interprets atoms, local identities, literal generations, and
  other VM-semantic values.
- `RegionSet` validates and retains the mutable process heap, attached
  fragments, literal owners, and external payload leases that the word may
  reference.
- `RunLease` grants one scheduler exclusive authority to mutate the process
  heap and its roots.
- A public root scope grants only call-bounded semantic projection and
  construction, never direct access to a raw word or owner table.

Ordinary process projection tests the low tag, validates the candidate against
the owner scope, and derives its local pointer from the selected live block. It
does not discover provenance from arbitrary address ranges and does not consult
a VM-global object table. An external reference resolves only after its tag
selects the external path. The owner slot is validated against the process's
attachment generation and epoch before the offset is used.

### Temporary tag-specific ownership bridge

The first vertical cannot make unmigrated boxed families non-owning by
declaration. Its transitional `Term::Clone`, `Term::Drop`, and collector trace
dispatch has explicit tag classes:

- immediates and migrated cons or tuple words clone as a bit copy and drop as a
  no-op;
- migrated fragment and literal references are non-owning words whose
  `RegionSet` attachment owns the lifetime;
- a family-specific `LegacyOwned` descriptor invokes the existing owner clone
  and drop contract; and
- tracing that descriptor visits every mutable interior term slot
  and rewrites any migrated process address it contains.

Every field in a migrated cons or tuple can contain any BEAM term. An edge to
an unmigrated family is a boxed descriptor whose exact header kind names that
family and whose single opaque payload word owns the current `Term`. The object
header scanner dispatches it through the bridge. An edge from a fragment to
that family is detached and recorded in the fragment manifest. An external
binary, resource, magic, or literal edge is always a descriptor backed by the
relevant process owner table or fragment manifest. There is no untagged pointer
from a migrated object into a legacy allocation.

The reverse direction is equally important. A legacy process-local container
that can contain terms must expose every interior slot to the bridge so a moved
cons or tuple address can be rewritten. A shared or immutable legacy container
whose interior cannot be rewritten may contain only detached or owner-relative
values; it cannot retain a direct process-heap address. Current shared HAMT
interiors are therefore a migration hazard and must either detach at the
boundary or gain a traceable process-local descriptor before they can contain
migrated words.

This bridge deliberately preserves owner work for unmigrated families. It does
not permit owner work for a migrated cons or tuple, and counters assert that
distinction. Each family migration deletes its `LegacyOwned` clone, drop, and
trace arm. `Term` can become `Copy` only after the last owning tag is gone.

### Process heap and collector

The process heap stores cons cells and variable-sized headered objects in
contiguous word blocks. A header defines object kind, size, and which following
words are term slots. External payload descriptors are shallow heap objects;
their separately owned bytes, resource state, or exact identity storage do not
move with the descriptor.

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

A fragment is a self-contained immutable term graph plus:

- one or more flat word segments;
- root offsets;
- an exact external-payload manifest;
- a VM identity and owner generation; and
- lifecycle state that makes transfer and retirement consuming operations.

Fragment edges may target their own segments and external payloads named in
their manifest. They may not target a sender heap, receiver heap, unrelated
fragment, or unpinned literal generation. A process heap may target an attached
fragment.

The lifecycle is:

```text
Building -> Unique -> AttachedUnique -> Integrated | Retired
                 \-> Shared -> AttachedShared -> Retired
```

Sharing is explicit and irreversible for that owner. `AttachedShared` cannot
integrate or expose mutable segment adoption. A unique attachment may:

- remain attached when retained slack is within policy;
- adopt a self-contained segment without copying; or
- copy the exact live subgraph into the process heap and retire the remainder.

Known-size builders reserve an exact flat owner and publish valid headers only
after every field and manifest entry is initialized. Unknown-size one-pass
builders use segment-relative references so growing the segment list does not
rewrite prior words. Seal-time swizzle is a bounded fallback for inputs that
cannot size and cannot remain segment-relative.

Direct receiver construction is allowed only when a consuming builder owns
fresh, unpublished, non-aliased data. An ordinary send whose sender retains the
term copies once into a fragment. It never publishes sender-heap addresses to
the receiver.

### Public Rust and BEAM interop

The public Rust surface preserves the useful distinction already visible in
the SDK:

- `TermRef<'call>` is a branded, non-`Send`, call-scoped handle;
- structural projections borrow through that handle and cannot outlive it;
- `TermBuilder<'call>` allocates through an explicit call environment rather
  than ambient thread-local storage;
- `OwnedTerm` owns a sealed detached fragment or an explicitly retained
  external resource and may cross threads when its payload contract permits;
  and
- async, dirty, suspended, and cross-VM work accepts owned terms or resources,
  not process-heap handles.

A call with no live structural borrow may allocate directly in the process
heap through rewritable root slots. When a structural borrow is live, the call
scope freezes movement of that process heap. Further allocation goes to a call
fragment. A collection request becomes pending, not silently ignored. At call
completion the runtime publishes or integrates returned roots, ends every
borrow, thaws movement, and performs a pending collection before BEAM execution
continues when required.

This freeze does not block the scheduler globally. It is bounded by the
synchronous call that already owns the process run lease. A call that can
suspend or move to another thread must convert its arguments to `OwnedTerm` or
resources before suspension.

Dynamic reentry must validate VM identity, PID generation, directory
generation, and owner epoch before it can reacquire a process context. A raw
pointer, PID alone, or scheduler-local address is not a reentry capability.

BEAM code observes normal term equality, ordering, hashing, formatting,
serialization, mailbox ordering, and exception semantics. Rust code observes
idiomatic borrowing and ownership. Neither surface exposes whether a value is
currently in young space, old space, a fragment, or a literal generation.

## Safety feature and migration control

Direct process addresses require an audited unsafe dereference somewhere in
the Rust implementation. ADR 0013 already governs the canonical audited
tagging, provenance, pointer recovery, and dereference kernel in
`dreamvm-term`. The selected word extends that kernel's contract; it does not
need a second representation-specific unsafe feature.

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

Feature off initially builds the old cons and tuple ownership control. That
control is temporary migration evidence. Once the word, root, and manifest
contract passes the vertical, the new cons and tuple tags become unconditional
and their representation feature plus old implementations are deleted. The
tag-specific owning bridge remains only for families not yet migrated. After
that flip, both collector builds have one identical transitional word encoding
and public API:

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

The first vertical needs only exact unique fragments and the manifest entries
used by lists, tuples, literals, binaries, and resources in its fixtures. The
collector may initially retain attachments rather than integrate them. Exact
integration and segment adoption follow behind counters. A general optimized
fragment policy is not a prerequisite for making the process heap real.

### Fragment before every term family

Lists and tuples form the first closed migrated allocation family, but their
fields accept every BEAM term. The tag-specific bridge traces each legacy
descriptor in a process object, and a fragment manifest owns each detached
legacy or external edge. No legacy box may point into a new heap unless the
root and interior scanner can rewrite that exact slot. Each later family
crosses the boundary once and deletes its clone, drop, trace, and manifest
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
owning copied terms with root slots and call fragments for list and tuple
fixtures. It need not redesign every NIF conversion or dirty transport before
testing the selected borrow contract.

### Architecture trigger before allocator re-profiling

[ADR 0028](../../decisions/0028-term-build-arena.md) deferred flat boxed objects
because allocator pooling addressed its measured workload. The trigger here is
broader than that old allocation probe. Owning execution words, stable-box
ledgers, graph-shaped messages, generated-code projection, public roots, and
the 64 KiB first slab share one representation ceiling. A fresh production
vertical must still measure allocator effects, but repeating the earlier
isolated allocator tournament cannot decide this cross-subsystem contract.

ADR 0028 remains accepted until an implementation commit amends or supersedes
it. This document records the evidence and the intended replacement; it does
not silently override the ADR.

## First reversible production vertical

The first vertical migrates cons cells and tuples together. They are the
smallest useful migrated allocation family: cons already exercises moving cells;
tuples introduce a variable-sized header and interior term slots; and nested
lists and tuples exercise sharing, roots, messages, literals, and Rust
structural projection.

The vertical is a compile-time build variant. Feature off builds the current
owning-word control. Feature on routes every cons and tuple handled by the
interpreter and its non-native runtime boundaries through the new word, heap,
and fragment contract, initially using the safe `ProcessHeap` object-owner
backend. All generated native execution is disabled. The variant is mutually
exclusive with the old `unsafe-arena` implementation until that implementation
is replaced. It does not branch per process and does not allow a legacy tuple
or cons representation to enter a new-family graph.

### V0: representation and authority proof

Before changing a constructor:

- specify the exact 64-bit tags and headers for every supported architecture;
- prove direct pointer alignment and provenance without reserving bit 48;
- prove external owner-slot and offset ranges against realistic literal and
  attachment counts;
- retain the centralized mutable root inventory and its executable lifecycle
  exclusions as the constructor migration proceeds;
- define consuming external-lease acquire, transfer, partition, and release
  operations;
- define the one-way family migration boundary and its bidirectional
  tag-specific clone, drop, and trace bridge for every unsupported term family;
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
from live owner provenance, rejects stale scopes and attachment tickets, and
shows by counters that direct projection performs no external-owner probe. It
proves reuse under explicit caller-supplied complete-scan premises. The
production scheduler now supplies one `RootInventory`, but the word proof does
not yet consume that runtime authority and is not production authority. It does
not change a current `Term` constructor or runtime path.

The one-way family boundary is now implemented by the feature-gated
[legacy family bridge](../../perf/experiments/term-heap-family-bridge.md). It
exhaustively matches every current physical family, rejects process HAMTs,
retains precise future binary, resource, and magic manifest obligations, and
routes owner and child-slot work through a safe `ProcessHeap` scope. No family
constructor has crossed yet.

### V1: interpreter list and tuple kernel

Implement flat cons cells and tuple headers in logical-size heap blocks. Route
real interpreter constructors, projections, equality, ordering, hashing,
formatting, and ETF paths through the new family. Implement both minor and
major relocation with exact root and interior rewrites.

All native execution remains disabled in the feature-on build. Opcode-family
filtering is insufficient because arbitrary arguments, literals, helpers,
exceptions, and returns can carry migrated words. Unsupported compound values
cross only through the explicit tag-specific bridge. Counters must show that a
migrated cons or tuple no longer performs per-object `Rc` or `Arc` allocation,
box-ledger insertion, or destructor scanning. Owner operations for each
remaining `LegacyOwned` tag are reported separately.

### V2: message and call fragments

Add exact unique fragments for list and tuple messages, detached ownership,
literal references, and NIF call allocation. Cover same-scheduler,
cross-scheduler, on-heap, and off-heap mailbox paths. Preserve selective
receive ordering and the ability to return a nested subterm.

Start with attachment retention. Add exact integration only after the root and
manifest counters prove exactly-once transfer. Add segment construction and
adoption only for measured unknown-size or sparse-retention workloads.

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

If the vertical clears the gates, amend the governing ADRs, select the kernel,
delete the legacy cons and tuple paths, make their non-owning tags
unconditional, and delete the temporary representation feature in the same
migration series. Other `LegacyOwned` tags keep the explicit transitional
bridge. The safe object-owner backend remains as the identical-word algorithmic
reference; `unsafe-arena` selects only the measured allocator and collector. If
the vertical hits a stop condition, retain the fixtures and counters, revise
the failed component only, and keep the current production representation until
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

One `RootInventory` schema is the sole list of process term holders. A
`RootScope<'run>` borrows the relevant slots mutably under the `RunLease` and
presents them to minor collection, major collection, explicit GC, hibernate,
exception unwind, and later native statepoints. Collectors do not accept an
independently assembled `Vec<&mut Term>` from each caller.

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

The implementation visits borrowed root segments into the collector adapter.
The arena build checks physical collection pressure before opening mutable root
segments, counting roots, or proving native-owner absence, so a non-collecting
slot performs no registry or root scan. Once admitted, immutable field lengths
and exact provider count contracts reserve the complete root vector in one
allocation. The safe compatibility build uses the same nonmutating plan because
it must predict the snapshots it adds to its young vector. If GC trace delivery
mutates the collecting process, the safe path refreshes the plan before the
single mutable enumeration. The inbox supplies an exact O(1) on-heap root count
packed into its existing message-count word, which reserves a large default
mailbox once without over-reserving for detached off-heap fragments or growing
the hot process record. Neither path clones term owners merely to describe
roots.

### Rewrite authority

Only the collector, holding the exclusive `RunLease`, heap mutation authority,
and mutable `RootScope`, may install forwarding state and rewrite execution
words. It rewrites:

- process roots named by the inventory;
- every term slot described by a moved object's header;
- every migrated pointer exposed by a `LegacyOwned` interior trace arm;
- remembered old-to-young edges selected by the write barrier; and
- roots and interior edges copied during unique-fragment integration.

It does not rewrite immutable fragment or literal words during ordinary
process collection. Their owner-relative references remain valid until their
validated owner generation retires. From-space forwarding state is never a
public value and is gone before the run lease is released.

### Manifest authority

The fragment manifest is the sole owner of external binary, resource, magic,
exact-literal, and detached legacy leases reachable from that fragment.
Builders record a lease before publishing the header that can expose it.
Sealing proves every external or legacy descriptor has exactly one matching
manifest entry or a defined shared lease. A fragment never relies on the clone
or drop behavior of a copied execution word to keep such an edge alive.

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
| Cons and `Boxed::Tuple` | Flat process words or flat fragment words | Make cons and tuple clone and drop no-ops in V1; delete the process cons slab path, shared-cons ownership flag, tuple `LegacyOwned` arm, tuple ledger entries, tuple stable-box visitor, and graph-shaped detached nodes |
| `Boxed::{Float, BigInt}` | Header plus inline scalar or digit words | Delete both `LegacyOwned` clone, drop, trace, copy, and ledger arms after scalar and digit layouts pass forced GC |
| `Boxed::{Pid, Port, Ref}` and the `MagicRef` shell | Immediate when the bit budget and provenance permit, otherwise fixed header words | Delete the identity owner arms while preserving canonical `erly-symbols` projection; a magic payload remains an external manifest lease |
| `Boxed::{Map, HamtMap}` | Flat-map words or a shallow descriptor to an explicitly owned persistent store | Delete map owner and recursive detachment arms; no shared HAMT interior may retain a direct process pointer |
| `Boxed::{Fun, NativeRecord}` | Headered shell with declared term slots and external descriptors | Delete stable outer owners and collector interior visitors only after every environment or record field participates in the header scanner |
| `Boxed::{Binary, BitBinary, Resource}` and magic payload | Shallow header in heap or fragment with independent payload in the owner manifest | Delete stable outer owners and per-word ownership flags; retain only payload-level leases and exactly-once finalization |
| `Boxed::MatchContext` | A separately proven unique or pinned cold descriptor | Delete its owner arm only after suspension, source-binary, cursor, and collector behavior have a complete lifetime proof |

After all families cross, delete owning `Term::Clone` and `Term::Drop`, ambient
atomic-allocation mode, address-bit owner flags, the boxed-allocation ledger,
stable-box live-address hash sets, graph-shaped `OffHeapTerm`, and unused
snapshot heap vectors. A family adapter that continues growing after its
scheduled deletion point is a stop condition.

The table is also the bridge deletion ledger. A family is not marked migrated
while its old tag can still own a payload or while an old container can hide a
migrated pointer from the scanner.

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

The default-flip packet measures resident-memory slope for stopped processes at
empty, immediate-only, one-cons, one-tuple, shallow-mailbox, and post-peak-shrink
states. It includes 10K and 100K process rows where the host permits them.
Report physical capacity and external manifest bytes separately from logical
live words. Compare current DREAM, the safe new-word backend, the new arena
backend, and pinned OTP; do not infer density from `size_of` alone.

The same packet forces major and explicit full collections after low survival,
high survival, attachment retention, and a transient peak. It reports live and
retained bytes before and after collection, reserved capacity, maximum
simultaneous from-space and to-space bytes, fragment and manifest bytes, and
the post-shrink floor. This accounting is a required default-flip gate even if
allocator and promotion tuning continues afterward.

### One or two VMs

The common embedding case must not pay for hypothetical many-VM support. A
process word carries no VM pointer and does no global VM lookup. The scheduler
already holds `VmTermContext`, `RegionSet`, and `RunLease` while executing. A
fragment or literal lookup touches an attachment slot only after the external
tag selects that path.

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
- manifest leases acquired, transferred, released, and outstanding by kind;
- process-local, detached, and cross-VM graph copies;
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
| Word encoding | Every immediate, direct address, external slot, header, forwarding state, maximum offset, stale generation, and malformed word | Layout assertions, property round trips, invalid-word rejection, and Miri where applicable |
| List and tuple behavior | Empty, proper, improper, deep, wide, nested, shared subterms, aliases, and cycles where a supported external type permits them | OTP differential for equality, exact equality, ordering, hashing, formatting, matching, and ETF round trips |
| Minor collection | Collection after every allocation point with roots in X, Y, dictionary, mailbox, exception state, and pending runtime state | Forced-GC fixtures plus exact root and rewrite counters |
| Major and full collection | Young and old sharing, dead old objects, old-to-young edges, repeated minors, low and high survival, attachments, transient peak, and post-peak shrink | Forced-GC fixtures, remembered-edge assertions, live, retained, reserved, and simultaneous from-space plus to-space peak accounting, and pause distributions |
| Lifecycle roots | Exception raise and catch, stacktrace, hibernate, yielding BIF, pending apply, deferred builder, dictionary write, I/O options, timer, and distribution state | One root-inventory fixture per state and OTP behavior where observable |
| Mailbox | Same and cross scheduler, on-heap and off-heap mode, sender retains or consumes, selective receive skips and removes, escaped nested subterm, receiver exit, and kill during transfer | Ordering differential, copy counters, owner-state assertions, and leak checks |
| Fragment lifecycle | Unique attach, explicit share, retain, exact integrate, segment adopt, allocation failure, rejected send, stale owner, and repeated retirement attempts | State-machine tests, exact root rewrites, and manifest accounting law |
| Literals and code | Nested literal subterms, module reload, old-generation purge, exact generation pin, and stale ticket | Differential behavior, generation assertions, and zero premature release |
| Binaries and resources | Heap binary descriptor, shared bytes, sub-binary, resource and magic payload, success, panic, partial build, integration, and receiver exit | Manifest acquire/transfer/release counters plus destructor-once assertions |
| Rust borrow | Decode borrowed list and tuple, allocate with no borrow, allocate with a structural borrow, return nested subterm, badarg, panic, and collection requested while frozen | Compile-fail lifetime tests, call-fragment counters, thaw-time GC, and no stale projection |
| Async and dirty work | Attempted borrowed escape, owned argument detachment, thread transfer, cancellation, result return, and dynamic reentry with stale epochs | Compile-fail rejection, typed runtime rejection, ownership accounting, and scheduler liveness |
| Cross-VM | Same semantic value in distinct VMs, local PID and reference, literal-backed term, detached term, shared binary, invalid destination, and stale VM identity | Equality and wire differentials, explicit classification, and copy/context counters |
| Native boundary | All generated native execution rejected in the initial build; later arbitrary inputs, literals, helpers, exceptions, returns, live registers, spills, and side exits at every statepoint | VM admission assertions first, then RA-6 root-map verification and interpreter differential |
| Density | Empty, immediate-only, one cons, one tuple, mailbox fragment, many small live objects, large transient peak, and shrink at 10K and 100K processes | PSS slope, heap and manifest counters, old control and safe new-word comparison, new arena comparison, and pinned OTP reference |
| Concurrency | Process migration, scheduler wake, message arrival during suspension, fragment publication, receiver exit, and resource finalization | Loom or deterministic schedule tests where possible, stress tests, and sanitizer runs |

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
  the tag-specific scanner or fragment manifest;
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

- Concrete binary, resource, magic, and literal adapters have not yet joined
  the consuming manifest nucleus and storage owner.
- The safe new-word owner backend still has to replace its snapshot control,
  but the temporary build authority now makes it impossible to activate with
  `unsafe-arena`. Its zero-sized `ProcessHeap` witness preserves the current
  safe heap and process layouts and adds no eager manifest.

These facts require design and proof, not a benchmark between arbitrary heap
variants. If any proof fails, report the failed invariant and design the
smallest alternative that can satisfy it.

### V0 facts now proved

- One typed `RootInventory` now owns running, `hibernate/0`, `hibernate/3`,
  and taskless collection. It links exhaustive storage-owner splits, consumes
  sealed zero-root authorities, and refuses taskless collection when an opaque
  native execution owner remains resident. The focused evidence lives in the
  [collector and root packet](../../perf/experiments/term-collector-root-tournament.md).
- One authoritative feature-gated 64-bit word now fixes every primary tag,
  external slot and offset field, flat header kind, transitional legacy kind,
  and heap-control state. Direct projection derives provenance from an
  owner-minted block scope, all narrower payloads require canonical upper
  zeros, and arbitrary words are classified or rejected without panic. The
  safe proof backend rejects stale generation and epoch tickets, makes the
  caller-supplied complete-scan premise explicit before reuse, and records zero
  external probes for direct projection. It does not yet consume the production
  `RootInventory` authority and therefore is not production authority. The
  focused evidence lives in the
  [term heap word packet](../../perf/experiments/term-heap-word-proof.md).
- The one-way compile-time family boundary and bidirectional ownership and
  trace bridge enforce the transition rule for every current physical family.
  Process HAMTs fail admission until detached, all ordinary container slots
  are exposed, and future external leaves retain their exact manifest kinds.
  Fresh per-callback brands prevent an admitted owner from escaping or entering
  a different heap's scope. The focused evidence lives in the
  [legacy family bridge packet](../../perf/experiments/term-heap-family-bridge.md).
- Feature-on VM admission rejects the shared legacy owning-term ABI required by
  every dynamic JIT and retained AOT entry. Safe lowering and AOT object
  inspection remain available. The exact feature matrix and diagnostic checks
  live in the
  [build-authority packet](../../perf/experiments/term-heap-kernel-build-authority.md).

### Facts that block the default flip

- ADR 0013's exact tag contract and ADR 0028's arena disposition have not yet
  been amended or superseded for production integration. ADR 0009's existing
  algorithmic measurement gate has not yet been cleared by the replacement
  `unsafe-arena`.
- The required 10K and 100K density packet has not yet compared the old
  control, safe new-word backend, new arena backend, and pinned OTP.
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
