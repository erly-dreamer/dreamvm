# 0041: Separate execution words from term ownership

Status: Accepted
Date: 2026-08-08

Amends: ADR 0013 (narrow `Term` representation).

Narrows: ADR 0028 (allocator pooling remains selected, while its deferral of
flat process objects no longer governs the structural-convergence program).

Relates to: ADR 0004 (canonical identity), ADR 0008 (differential testing),
ADR 0009 (feature-gated unsafe performance paths), ADR 0025 (Rust-native NIF
boundary), ADR 0029 (Rust and BEAM interop), and ADR 0040 (internal and
external identity provenance).

Design homes:

- [term and heap kernel migration](../design/term/term-heap-kernel-migration.md)
- [execution-word holder and detachment inventory](../design/term/execution-word-holder-inventory.md)
- [runtime architecture ceiling-removal plan](../plans/runtime-architecture-ceiling-removal.md)

## Context

The current `dreamvm_term::Term` has the desired eight-byte outer size, but it
is an owner rather than an execution word. Its manual `Clone` and `Drop`
implementations retain, copy, or release payloads according to the tagged
family. `ProcessHeap`, interpreter registers, roots, messages, continuations,
and detached owners all store that owning value.

The first migration proof retained the same law inside family-specific
`LegacyProcessTerm` and `LegacyDetachedTerm` wrappers. That was useful for
classifying every current family, but it cannot be the production bridge. A
register or heap field can contain any BEAM term. Storing an old owning value
in one execution slot while another slot stores a copyable word creates two
ownership rules inside one graph.
Movement, root rewriting, message transfer, native spills, and stopped
continuations would then depend on which family happened to occupy the slot.

The structural-convergence program instead needs one value-movement law from
its first production constructor. Storage owners may remain family-specific
during migration. Execution storage may not.

The current proof types have no production constructor, and generated native
execution already fails closed when the migration feature is selected. The
contract can therefore be corrected before runtime state depends on the
transitional owning descriptor.

## Decision

### One private execution value and explicit owners

DREAM adopts one private `ExecutionWord` for all running and stopped VM term
storage. Version 1 has these properties:

- it is exactly 64 bits with eight-byte alignment;
- it is `Copy` from its first production use and has no drop glue;
- copying or dropping it performs no retain, release, allocation, trace,
  family dispatch, or counter update;
- raw construction, raw decoding, and owner-table access remain private;
- a word alone grants neither pointer provenance nor storage lifetime; and
- it never serves as a public Rust ownership or borrowing type.

`RegionSet`, process heaps, fragments, exact literal generations, and exact
external manifests own every reachable allocation and lease. An unmigrated
family survives only inside a family-specific owner-level descriptor held by
one of those authorities. Its child values use `ExecutionWord` slots or exact
Fragment or literal ranges. A descriptor never stores `Term`, `OffHeapTerm`,
an untyped payload, or a hidden raw process pointer. An `ExecutionWord` may
refer to that descriptor through an external owner slot. An owning value
itself never occupies an X or Y register, stack slot, root, heap field,
message, scheduler bank, activation spill, exit record, or stopped
continuation.

The current owning `Term` remains a temporary implementation input until a
family migrates. It is not the selected execution-storage type. The current
`OffHeapTerm` remains a temporary detached owner until `Fragment` replaces its
boundaries. Neither bridge becomes a second permanent representation.

### Public Rust ownership remains natural

Public Rust code continues to use:

- `TermScope<'call>`, which carries one `VmTermContext`, validated
  `RegionSet`, Fragment, and literal authority, and an invariant lifetime
  brand;
- `TermRef<'call>`, a copyable, non-`Send`, non-`Sync` pair of one private
  `ExecutionWord` and a borrow of that scope;
- `BifArgs<'call>`, which borrows an execution-word slice and one scope rather
  than materializing an array of wider public handles;
- structural projections whose borrows cannot outlive that handle;
- `TermBuilder<'call>` through an explicit `NativeCall<'call>` environment;
  and
- `OwnedTerm`, exactly `Inline(PortableImmediate)` or
  `FragmentRoot(SharedSealedFragment, RootId)`.

No public API exposes an `ExecutionWord`, owner slot, raw process address, or
manifest entry. A synchronous call may freeze movement for its process while
structural borrows are live and allocate further results in a call fragment.
Async, dirty, suspended, cross-thread, and cross-VM work converts explicitly
to owned storage before escape.

`PortableImmediate` admits only the portable small-integer, atom, and nil
forms and never admits the interpreter non-value. Every compound or boxed
`OwnedTerm` is Fragment-backed. Borrowing an `OwnedTerm` creates a `TermRef`
under an explicit scope. Converting a borrowed value to owned storage builds a
Fragment, and cloning an `OwnedTerm` explicitly shares its sealed immutable
Fragment. The raw and old-owner conversion seams named `from_raw`, `into_raw`,
`from_off_heap`, and `into_off_heap` are not part of the selected API. Their
replacements are scoped copy, borrow, `TermBuilder::install_owned`, and
`TermBuilder::attach_owned` operations. Cross-VM construction always uses a
destination factory that reclassifies identities and reacquires leases.

The stateless native callback shape is conceptually higher ranked over the
call brand:

```text
for<'call> fn(&mut NativeCall<'call>, BifArgs<'call>)
    -> NativeOutcome<'call>
```

`NativeCall` owns the explicit `TermBuilder` and process or call-Fragment
authority. A synchronous return or exception is installed into resident or
owned storage before the brand ends. Neither `TermRef` nor `ExecutionWord` can
be retained by a future, continuation, reply cell, or public owner.

### Versioned contract set

The following internal schemas are frozen for the first production vertical.
Their Rust field layout may remain private, but every producer and consumer
must agree on the named version and semantic fields.

| Schema | Version anchor | Frozen contract |
| --- | --- | --- |
| Execution value | `execution-word-v1` | Primary tags, bit widths, canonical encodings, copy/no-drop law, and owner-scoped projection |
| Flat object storage | `object-header-v1` | Heap-control classes, object kinds, payload-word count, forwarding limit, and scanner selection |
| Process storage authority | `region-set-v1` | Direct blocks, owner slots, generations, epochs, validation, retirement, and complete-scan reuse law |
| Collector join | `root-inventory-adapter-v1` | Exclusive-authority contract, lifecycle, category, exact slot counts, one mutable enumeration, zero authorities, native zero-or-dynamic state, and rewrite capability |
| Detached graph | `fragment-v1` | VM domain, owner generation, segments, roots, consuming state machine and terminals, directed edges, attachment, and exactly-once retirement |
| External lifetime | `external-manifest-v1` | Per-edge lease identity, family, exact owner generation, descriptor location, transfer, partition, and release |
| Deferred family | `owner-descriptor-v1` | Exact family, storage owner, closed child-storage form, projection/copy/scanner obligations, and deletion prerequisite |

A static artifact, native entry, root adapter, Fragment, or owner ticket with
another schema version is rejected before use. Version mismatch never falls
back to interpreting raw bits as the current schema. A later version requires
an ADR that names its compatibility or coordinated replacement rule.

No production `ExecutionWord` constructor may land until these ADR and design
contracts agree. Proof-only constructors remain doc-hidden and cannot enter a
production holder.

### `execution-word-v1`

The low three bits select one class:

| Bits `[2:0]` | Class | Payload |
| --- | --- | --- |
| `000` | Direct boxed | Complete eight-aligned process address |
| `001` | Direct cons | Complete eight-aligned process address |
| `010` | Small integer | Signed i61 |
| `011` | Atom | Canonical 24-bit registry index, with canonical zero upper bits |
| `100` | External boxed | 28-bit one-based owner slot and 33-bit word offset |
| `101` | External cons | 28-bit one-based owner slot and 33-bit word offset |
| `110` | Special | Exact nil or interpreter-private non-value code |
| `111` | Heap control | Invalid as an execution value |

The external owner field admits slots `1..=268435455`; slot zero is invalid.
The offset field admits `0..=8589934591` words. Owner generation,
attachment-table generation, and replacement epoch are full-width nonzero
`u64` authorities outside the hot word. They never wrap. Exhaustion
terminalizes reuse.

A direct word contains a numeric address candidate, not dereference authority.
Projection validates an exact object start in a live process block and derives
the pointer from that block's provenance. An external word validates its slot,
generation, epoch, owner kind, segment bound, object start, and shape before
projection. Bit 48 and every other address bit remain address payload; no bit
encodes ownership.

The private non-value code may exist only at its interpreter boundary. Public
projection, mailbox publication, ETF, and Fragment sealing reject it.

### `object-header-v1`

Flat storage words whose low tag is `111` use bits `[5:3]` as a control class:

| Bits `[5:3]` | Control | Remaining fields |
| --- | --- | --- |
| `000` | Header | Eight-bit kind in `[13:6]`, 50-bit payload-word count in `[63:14]` |
| `001` | Forwarding | Zero-based to-space word offset, limited to 50 bits |
| `010` | Uninitialized | Canonical zero payload |
| `011` | Free | Canonical zero payload |
| `100..111` | Reserved | Rejected by version 1 |

An object contains at most `2^50` words including its header. Header kind
codes are:

```text
01 tuple, 02 float, 03 big-int, 04 ref, 05 magic-ref,
06 fun, 07 port, 08 resource, 09 pid, 0a flat-map,
0b hamt-map, 0c binary, 0d bit-binary, 0e match-context,
0f native-record
```

Cons cells remain two headerless term words. Every header kind has one exact
scanner that identifies its `ExecutionWord` fields and external descriptors.
Unknown kinds, noncanonical control payloads, object overruns, and forwarding
targets outside current to-space fail closed.

The former `0x80..=0x8f` legacy header range is not part of
`object-header-v1`. Those codes identify owner-level families under
`owner-descriptor-v1`; they do not place an owning `Term` word in a process or
Fragment object.

### `owner-descriptor-v1`

Each deferred family has one typed descriptor owned by a `RegionSet`,
Fragment manifest, or exact literal owner. The descriptor records:

- the exact physical family;
- the concrete owner capability and nonzero generation;
- whether its value may be projected, copied, or transferred;
- every mutable interior execution-word slot, when any exist;
- every external lease it retains; and
- the family evidence that deletes the descriptor.

There is no generic descriptor whose contents can hide another family.
Immediates have no descriptor. A descriptor cannot expose an unvalidated
pointer, and an immutable interior cannot retain a direct process address. A
descriptor's term-bearing children use exactly one closed
`DeferredChildren` form:

```text
Resident { slots: Box<[ExecutionWord]> }
Fragment { segment: SegmentId, first_word: WordOffset, len: WordCount }
Literal { generation: LiteralGeneration, segment: SegmentId,
          first_word: WordOffset, len: WordCount }
```

`Resident` slots are mutable storage owned by the `RegionSet` descriptor
registry. Its exact scanner yields every slot once. `Fragment` and `Literal`
name immutable, seal-validated child-word ranges co-located in the descriptor's
exact recorded Fragment or literal owner. A range cannot name storage from a
different owner, recover an owner through a global lookup, or outlive that
owner. These ranges are not visited or rewritten during process collection.
None of the three forms may contain or alias a `Term`, `OffHeapTerm`, untyped
payload, or direct process pointer.

`DeferredFunDescriptor` carries only fun metadata, typed identity and code
leases, and one `DeferredChildren` whose words are in environment order.
`DeferredFlatMapDescriptor` carries pair count and ordering metadata, and its
children are exactly `key0, value0, key1, value1, ...`.
`DeferredNativeRecordDescriptor` carries record metadata and field names, and
its children are values in definition order. Their owner slots are the only
edges from execution storage to those descriptors.

HAMT maps use a separate detached-only descriptor. `HamtDescriptor` owns
`Arc<PersistentMapStore>` and has no mutable process word slots. The store is
an immutable persistent HAMT of `PersistentKey` and `PersistentValue`; each
contains one closed `PersistentRoot`:

```text
Inline(PortableImmediate)
FragmentRoot { backing: Arc<SealedFragmentBacking>, root: RootId }
```

The inline arm admits only small integers, atoms, and nil. It rejects the
interpreter non-value and every boxed or compound value. A multi-root Fragment
may retain a compound key and value together. Canonical-order schedules and
iteration snapshots retain root handles or positions, never `Term` values.
BEAM equality, exact equality, hash, and ordering are evaluated under the
store's exact owner scope. An update converts each new key and value before it
structurally shares the immutable HAMT path. Returning a compound key or value
attaches it through the caller's `TermBuilder`.

Same-domain movement may retain a persistent root. Cross-VM movement rebuilds
every root through the destination factory, reacquires identity and external
leases, recanonicalizes keys, and rejects duplicates under destination BEAM
equality. The bridge may not rebuild an entire map into one new Fragment for
each update, reject nested maps, or retain a direct process pointer. Binary,
resource, magic, identity, and literal descriptors retain exact leases in
their owning manifest.

The legacy family codes remain fixed for exhaustive classification:

```text
80 cons, 81 big-int, 82 float, 83 ref, 84 magic-ref,
85 fun, 86 port, 87 resource, 88 pid, 89 tuple,
8a flat-map, 8b hamt-map, 8c binary, 8d bit-binary,
8e match-context, 8f native-record
```

V1a admits no legacy cons or tuple descriptor. The first functional vertical
migrates those families completely. Each later family removes its descriptor,
owner operations, and bridge counters in the same family migration.

### `region-set-v1`

One process `RegionSet` validates and retains:

- mutable young and old process blocks with exact base provenance, word
  extents, nonzero generations, and object-start metadata;
- one-based attachment slots for Fragments, exact literal generations, and
  deferred-family descriptors;
- each slot's owner kind, segment bounds, nonzero generation, and replacement
  epoch; and
- the concrete manifest and owner capabilities needed by those slots.

The `RegionSet` is storage authority, not VM semantic identity or execution
authority. `VmTermContext` interprets atoms and identities. A non-cloneable
exclusive execution/collection authority authorizes mutation of one exact
process, heap epoch, and root scope. The adapter contract does not require that
authority to have the final `RunLease` representation. Ordinary direct
projection performs no owner-table lookup, lock, reference-count operation,
allocation, or VM-count-dependent branch. Only an external tag enters the
attachment table.

Slot retirement and reuse require a stopped process plus one complete scan of
roots, process interiors, attached roots, manifests, and stopped native state.
A stale generation or epoch fails before slot access. Generations and epochs
never wrap.

### `root-inventory-adapter-v1`

The scheduler's typed `RootInventory` remains the sole classification of
process term holders. Its version 1 execution-word adapter:

- consumes a `RootScope` together with the non-cloneable exclusive
  execution/collection authority for that exact process and heap epoch;
- records one lifecycle (`Running`, `Hibernate0`, `Hibernate3`, or
  `Taskless`);
- enumerates segments in `RootCategory` order with exact declared counts;
- yields mutable `ExecutionWord` slots exactly once to the collector;
- retains owner-minted zero authorities for impossible, detached, attached,
  and opaque classes;
- represents `RootCategory::NativeStatepoint` as the closed version 1 choice
  `Zero(NativeStatepointRootAuthority)` or
  `Dynamic(ExecutionWord slots)`, with exact counts and one mutable
  enumeration for the dynamic arm; and
- rejects a count mismatch, stale owner, or unclassified holder before
  movement.

Minor, major, full, hibernate, poison, and later native-statepoint collection
consume this same adapter. A collector cannot accept an independently
assembled `Vec<&mut Term>` or a mixture of owning and non-owning root slots.

C1/V1a mints the abstract authority only from the current scheduler's already
exclusive mutable task/process collection boundary. That compatibility mint
cannot escape, cross a thread, or coexist with another mutator. C3 replaces it
with the production `RunLease`, which becomes the sole mint without changing
`root-inventory-adapter-v1`. V1a can construct only the native `Zero` arm and
rejects `Dynamic`; the post-term native vertical opens `Dynamic` under the same
adapter and production `RunLease`. The version 1 root contract therefore does
not silently change when generated execution is later admitted.

### `fragment-v1`

A Fragment owns:

- its exact VM identity domain and nonzero owner generation;
- one or more flat word segments using `execution-word-v1` and
  `object-header-v1`;
- every exported root as an exact segment and word offset;
- one `external-manifest-v1`; and
- one state in the consuming lifecycle below.

| Owning state | Successful consuming successor | Consuming terminal |
| --- | --- | --- |
| `Building` | `SealedUnique` | `Retired` on abort, panic, allocation failure, or seal rejection |
| `SealedUnique` | `InTransit` or `SharedImmutable` | `Retired` when the unique owner is cancelled or dropped |
| `InTransit` | `AttachedUnique` | `Retired` on rejected transfer, receiver exit, stale destination, or cancellation |
| `SharedImmutable` | `AttachedShared` | `Retired` when the final shared owner is released |
| `AttachedUnique` | `Integrated` | `Retired` when retained attachment ownership ends |
| `Integrated` | None | `Retired` after its consuming partition is installed |
| `AttachedShared` | None | `Retired` when the final attachment and shared owner are released |

`Retired` is terminal and cannot be reused or retired twice. A failure consumes
the state that encountered it; it does not roll back to an earlier owner whose
manifest could then be released again.

The unique states name the whole owner. After sharing, `SharedImmutable` and
`AttachedShared` name individual capabilities over one immutable backing; a
capability may be consumed while other shared capabilities remain. Only the
final capability retires the backing and its manifest.

`Building` is private and mutable. Sealing validates every header, edge, root,
manifest entry, and canonical word before publication. Fragment edges target
the same Fragment or payloads retained by its manifest. They never target a
sender heap, receiver heap, unrelated Fragment, or unpinned literal
generation.

Sharing is explicit and irreversible for that owner. A shared Fragment is
immutable and cannot integrate. Attachment installs an exact owner ticket in
the receiver's `RegionSet`. Only a proven unique attachment may integrate or
transfer a self-contained segment. Integration partitions roots and manifest
leases, then retires the source exactly once. Attachment retention is the
initial production policy; integration, adoption, chunk sizing, and placement
thresholds remain measurable policy.

Every owning state carries the one manifest lineage. Retiring `Building`
drains exactly the leases acquired before failure. Retiring `SealedUnique` or
`InTransit` releases every lease not already transferred. A non-final shared
drop changes only shared-owner authority; the final `SharedImmutable` or
`AttachedShared` owner releases the manifest exactly once. These terminals
preserve the manifest conservation law below on success, failure, and final
owner drop.

`OwnedTerm` is exactly a portable immediate or a root in one shared sealed
Fragment backing. An external resource reachable from the value is retained
by that Fragment's manifest. `OwnedTerm` never wraps an execution word without
its owner and never exposes a raw owner conversion.

### `external-manifest-v1`

Each manifest entry corresponds to one descriptor edge, not merely one unique
payload allocation. It records:

- a nonzero entry identity;
- one kind: binary, resource, magic payload, exact literal generation,
  identity or external-node lease, or typed deferred-family lease;
- the exact concrete owner generation;
- the descriptor's segment and word offset; and
- one typed lease carrier whose destructor cannot unwind.

A builder acquires a lease before publishing the descriptor that names it.
Construction failure releases every acquired lease. Seal proves a one-to-one
mapping between descriptor edges and entries. Sharing retains the manifest as
part of the immutable owner; it does not infer leases from copied words.

Transfer, segment adoption, and integration are consuming partitions. Every
path, including panic, allocation failure, rejected send, selective-receive
escape, receiver exit, stale owner, and VM teardown, satisfies this law per
kind and generation:

```text
acquired leases = transferred leases + released leases
```

The execution word never performs lease accounting. Cross-VM use requires an
explicit destination factory that reclassifies identities and reacquires every
destination lease. A VM-local ticket cannot be reinterpreted under another
`VmTermContext` or `RegionSet`.

### Detached signals and resident mailbox values

V1a replaces procedural signal detachment with one exhaustive typed carrier.
`DetachedTerm` is internal, move-only, and exactly:

```text
Inline(PortableImmediate)
UniqueFragmentRoot(SealedUniqueFragment, RootId)
```

The inline restrictions match `OwnedTerm`. Compound and boxed values always
use the unique Fragment arm. Explicitly consuming a `DetachedTerm` may produce
a `SharedFragmentRoot`; implicit cloning or graph-shaped fallback is not
allowed.

The change is atomic across every term-bearing field in `Signal`,
`StagedSignal`, `StagedEntry`, `StagedToken`, `CrossSchedSignal`, and their
reply-cell types. It includes messages, exit, port-exit, and monitor-down
reasons, system-task identifiers, alias messages, sequential-trace labels,
introspection results, dictionary keys and values, request values, and every
field currently represented by `OffHeapTerm` in cross-scheduler transport.
Pid, port, reference, and atom fields that are identity-only stay typed as
identity values.

The process-owned fiber completion holders are part of the same V1a closure,
not C2 durable-subsystem work. `FiberPark::MultiCall` owns each accumulated
reply and server-down reason as a move-only `DetachedTerm` while the gather is
parked. Re-parking moves the complete state without cloning a carrier. Normal
completion consumes every carrier through the process resume builder; timeout,
interruption, cancellation, process exit, replacement, or drop retires every
unconsumed carrier exactly once. `FiberDeliver::EvalReturn` owns an `OwnedTerm`;
`FiberDeliver::EvalRaised` owns its reason and stacktrace as `OwnedTerm` values
beside the typed exception class. The next fiber poll consumes that completion.
Cancellation, process exit, replacement, failed resume installation, or drop
releases its owned roots exactly once. None of these fields may remain an
`OffHeapTerm` or carry a resident word or borrow.

One stable `InboxProducer` ordered queue remains the publication path. A
queued record owns its `DetachedTerm` until the receiver drains or retires it.
Drain attaches or copies through the receiver's `TermBuilder`; it never
publishes a sender execution word. Resident mailbox term storage is the closed
choice:

```text
Heap(ExecutionWord)
AttachedFragment(AttachedFragmentRoot)
```

The heap arm is a `RootInventory` slot. The attached arm is retained by the
receiver's `RegionSet` and is immutable during process collection. There is no
parallel Fragment queue and no Boolean that asks a later consumer to infer
which owner law applies. V1a first publishes unique Fragments and retains
attachments. Sharing, integration, adoption, and placement remain C2 policy.

The same `DetachedTerm` boundary is the selected carrier for later durable
subsystems, but their conversion stays owned by C2: spawn, timers,
distribution, ETS, persistent terms, native inboxes, socket delivery,
resource-retained state, and term-valued VM settings. V1a does not claim those
subsystems merely because their eventual carrier is frozen here.

### Suspension and completion ownership

An opaque future may not retain an execution word or return a resident term.
The selected `TrapFuture` is a `Send` future whose output is
`TrapCompletion`:

```text
TrapCompletion =
    Owned(Result<OwnedTerm, OwnedException>)
  | Resume(Box<dyn ResumeRecipe + Send>)
```

`OwnedException` stores every term field as `OwnedTerm`. The `Owned` arm is
for a complete owned BEAM result graph. A `ResumeRecipe` owns typed
`Send + 'static` plain data and may own exact detached resources, including
Fragment-backed values and external leases. It consumes itself under a
`ResumeContext<'_>`. That context supplies the exact process, a `TermBuilder`,
and the destination installer. The recipe returns only a `Returned` or
`Raised` disposition after installing its result; it cannot return or retain an
`ExecutionWord` or `TermRef`. A detached resource remains visible in the
recipe's ownership accounting until it is transferred to the builder or
released.

Generic producer adapters require captures and builders to satisfy their exact
`Send + 'static` owned contract. Because `ExecutionWord`, `TermScope`,
`TermRef`, `BifArgs`, and resident builders are not `Send`, raw process capture
fails at the type boundary. Producers choose either a complete `OwnedTerm` or
typed data and detached resources plus a resume recipe. Plain I/O results do
not need an intermediate BEAM graph off scheduler merely to satisfy this rule.

The process's `MailboxAwait` state owns one move-only
`MailboxResumeRecipe` while parked, beside its reference identities, deadline,
cleanup authority, and scan state. The recipe contains no raw `ExecutionWord`
or `TermRef`, but may own typed `Send + 'static` plain data and exact detached
resources. `Zero(OpaqueMailboxAwait)` means zero mutable process-word roots; it
does not mean the state is scalar-only or owns nothing.

Resolution first takes the complete await state so a wake cannot consume the
recipe twice. On a match, timeout, or interruption, the recipe consumes itself
with exactly one of `Message(TermRef<'_>)`, `TimedOut`, or `Interrupted` under
`ResumeContext<'_>`. Successful destination installation commits all builder
transfers. Construction failure, panic containment, or install failure rolls
back every unpublished builder allocation and releases every acquired or
untransferred detached lease exactly once. Cancellation and process exit take
and drop the recipe without invoking it. Failure to install the await state
consumes and retires the candidate recipe exactly once, returns a typed failure
without the recipe, and leaves no parked owner. Timer and monitor cleanup
follows the same
terminal; no path may both invoke and drop the recipe as an unconsumed owner.
Raw and state-returning built-ins use this builder and installer rather than a
raw-term shortcut.

`YieldingBifContinuation` and `DeferredMessageBuilder` are deliberately
different. They remain process-owned, non-`Send` state with exact
`ExecutionWord` fields, declared `RootInventory` counts, and one complete
mutable scan. They are neither fragmented nor rejected. The migration build
removes the old trap and mailbox constructors in the same series, converts the
central native-trap and generated dirty paths first, then converts manual
producers. It does not blanket-disable traps or mailbox awaits.

### Fail-closed build combinations

The first production vertical is interpreter-only. Selecting it rejects:

- the current `unsafe-arena` process-heap authority;
- the legacy owning native-term ABI;
- dynamic JIT execution; and
- retained AOT execution.

Safe lowering, object generation, and artifact inspection may remain
available when they cannot execute or materialize an owning term. Generated
execution resumes only after its statepoint, literal, helper, exception,
return, spill, and side-exit paths consume the same versioned word, roots,
manifest, and code-binding authorities.

The replacement arena and compacting collector remain an ADR 0009
feature-gated algorithm over the identical word and owner contract. They need
fresh evidence. Evidence for the current cons arena, bit-48 ownership flag,
stable-box ledger, or ambient thread-local allocator does not transfer.

### Atomic interpreter-only V1a boundary

The first functional migration commit is one atomic interpreter-only slice.
It changes every arbitrary-term process execution holder together:

- `ProcessHeap` storage and the collector's root slot type;
- interpreter X and Y banks, Y frames, and unwind storage;
- process dictionary, exception, stacktrace, pending apply, yielding BIF,
  deferred builder, pending dictionary write, I/O option, and resident inbox
  roots;
- the `RootInventory` adapter for running, hibernating, and taskless scopes;
- complete list and tuple construction, projection, comparison, hashing,
  formatting, matching, ETF, copying, and relocation;
- the minimum `fragment-v1` build, seal, unique transfer, attach, retain, and
  terminal-retire path, including exact manifest conservation;
- exact literal, public `OwnedTerm`, public-call, process-message,
  cross-scheduler, cross-thread, and cross-VM conversions for every migrated
  cons or tuple value that reaches those boundaries;
- family-specific deferred descriptors using the closed `DeferredChildren`
  forms, including the detached-only `PersistentMapStore` HAMT bridge;
- the exhaustive `DetachedTerm` conversion of signals, staging records,
  cross-scheduler records, reply cells, and parked fiber multi-call replies and
  down reasons, plus owned fiber eval completion and the closed resident
  mailbox form; and
- the owned-completion or `ResumeRecipe` protocol for trap futures and mailbox
  await resume, while yielding and deferred-builder process state remains
  exact resident roots.

Every other family enters through an owner-level descriptor and exact scanner
or is rejected at admission. The HAMT bridge remains detached-only and stores
only persistent roots. C2 still owns the remaining durable subsystem
conversions and Fragment placement policies. All native execution remains
disabled. A smaller production change, such as one register, one root category,
one signal arm, or one suspension constructor, is not accepted because it
introduces a second value-movement law inside an arbitrary BEAM graph.

V1a is complete only with:

- layout, canonical encoding, malformed-word, stale-owner, generation,
  maximum-offset, and cross-VM property tests;
- compile proofs for `Copy`, no drop glue, private raw construction, and the
  rejected feature matrix;
- exhaustive family admission and scanner tests, including exact binary,
  resource, magic, identity, literal, and legacy lease conservation;
- descriptor-shape tests proving exact resident slot enumeration, immutable
  Fragment and literal range validation and exact owner co-location, fun
  environment order, flat-map pair order, native-record field order, and the
  absence of `Term`, `OffHeapTerm`, untyped payload, or process-pointer storage
  in descriptors or their manifest lease carriers;
- persistent-store tests covering nested map keys and values, canonical
  equality, hash and order, immutable path sharing, root-handle snapshots,
  same-domain retention, cross-VM rebuilding, and destination duplicate
  rejection without whole-map Fragment rebuilding;
- root-inventory count and poison tests for running, `hibernate/0`,
  `hibernate/3`, and taskless collection;
- forced minor, major, and full collection through every migrated holder;
- real pinned-OTP `.beam` list and tuple differentials for behavior and ETF;
- same-scheduler, cross-scheduler, cross-thread, cancellation, sender
  observation, and cross-VM transfer tests;
- build, seal, attach, rejected-transfer, final-owner, literal, and public
  owned-term tests for the minimum V1a Fragment path;
- exhaustive signal-carrier tests for every term-bearing arm, FIFO and priority
  ordering, receiver exit, cancellation, attachment retention, and resident
  heap or attached-Fragment classification;
- fiber completion tests covering multi-call reply and server-down accumulation,
  re-parking, timeout, interruption, cancellation, process exit, eval return,
  eval raise, failed resume installation, and exactly-once detached or owned
  retirement;
- compile-fail and runtime tests proving that trap futures cannot capture or
  return `ExecutionWord` or `TermRef`, owned completions and resume recipes
  retire exactly once, mailbox await has zero process-word roots while retaining
  its exact recipe ownership, every match, timeout, interruption, cancellation,
  exit, and install-failure terminal conserves recipe and builder resources, and
  yielding or deferred builder roots are counted and scanned exactly;
- one real pinned-OTP `.beam` fixture that constructs a map above the flat-map
  limit with nested list and tuple keys and values, captures it in a fun,
  crosses a signal and cross-scheduler boundary, forces collection and yield,
  suspends and exercises cancellation, performs an ETF round trip, and checks
  the exact result, with a native-record companion fixture when required; and
- counters proving zero clone, drop, retain, release, owner lookup, and family
  dispatch from ordinary execution-word movement.

The V1a series does not claim completion while any of these superseded seams
remain reachable in the migration build:

- owning `Term` in an execution holder, descriptor child, root adapter,
  resident mailbox value, yielding continuation, or deferred builder;
- `LegacyProcessTerm`, `LegacyDetachedTerm`, `Term`, `OffHeapTerm`, `Any`, or a
  raw process pointer as an `owner-descriptor-v1` payload;
- shared HAMT keys, values, or canonical-order caches that store `Term` rather
  than `PersistentRoot` handles;
- public or native-boundary `from_raw`, `into_raw`, `from_off_heap`, or
  `into_off_heap` conversion, ambient construction authority, or an argument
  slice of owning terms;
- `Signal::detach_payloads`, an `OffHeapTerm` field in any signal, staging,
  cross-scheduler, token, or reply-cell record, a second signal Fragment queue,
  or the resident mailbox `off_heap` Boolean;
- an `OffHeapTerm` in `FiberPark::MultiCall::{replies, server_down}` or
  `FiberDeliver::{EvalReturn, EvalRaised}`, or a fiber terminal that can clone,
  leak, or retire one of those owners twice;
- a trap future returning `Result<Term, Exception>`, a raw-term trap or mailbox
  constructor, an `OwnedException` containing resident terms, or a recipe that
  can return or retain an execution word, a mailbox await without one exact
  recipe owner, or a recipe terminal without builder rollback and lease
  conservation; or
- an uncounted term-bearing field in `YieldingBifContinuation` or
  `DeferredMessageBuilder`, or any attempt to make those process-owned states
  opaque, detached, or `Send`.

`OffHeapTerm` may remain only in C2-owned holders named by the inventory. Its
continued existence there does not authorize reuse at the V1a signal,
suspension, descriptor, public-call, or migrated list and tuple boundaries.

Process-density, allocation, live and retained bytes, simultaneous-space peak,
pause, and safe-versus-arena evidence still gate the later default flip. That
ledger includes descriptor registries and child storage; HAMT nodes, root
handles, Fragment backings, caches, snapshots, and `Arc` operations; queued
`DetachedTerm` and attachment-table retention; resume-recipe state; large and
nested HAMTs; and deep signal and mailbox backlogs. Before the resident mailbox
representation is selected, the evidence packet must record and accept an
explicit measured size and maximum-indirection bound for both
`Heap(ExecutionWord)` and `AttachedFragment(AttachedFragmentRoot)` entries. C0
does not fabricate that numeric bound: selection remains blocked until the
implementation measurement supplies it. These gates do not permit an owning
execution slot during V1a.

## ADR 0013 amendment

ADR 0013 remains the record that selected an eight-byte tagged representation,
immediate small integers and atoms, private pointer projection, canonical BEAM
semantics, and audited provenance handling. ADR 0040 remains authoritative for
pid, port, reference, and VM-identity provenance.

This ADR supersedes ADR 0013's assumption that the tagged `Term` owner is the
final execution value. It also supersedes any transitional rule that permits
an owning `Term` inside execution storage until the last family migrates. The
new private `ExecutionWord` reuses compatible tag choices but separates value
movement from storage ownership immediately.

### ADR 0028 narrowing

ADR 0028's CLI allocator selection remains in force: jemalloc is the default,
mimalloc remains an opt-in choice, and embedding applications retain allocator
control. Its decision to defer flat process objects behind the old allocation
revisit triggers no longer governs this program.

The trigger is now structural: owning register words, stable-box ledgers,
graph-shaped detachment, generated-code projection, public roots, and fixed
cons slabs share one ownership ceiling. The replacement arena still needs
fresh allocator, density, and pause evidence under ADR 0009 before becoming
the default.

## Consequences

- Runtime value movement has one law before any family constructor migrates.
- Deferred families can move independently without entering hot execution
  storage as owners.
- Public Rust retains ordinary ownership and borrowing instead of exposing VM
  representation details.
- The first functional commit is wider than one term family implementation
  because every arbitrary-term holder must change together.
- V1a includes the minimum Fragment and boundary conversions required by
  migrated lists and tuples, the complete typed signal and cross-scheduler
  carrier, process messages, fiber reply and eval completion holders, and the
  trap and mailbox suspension completion protocol. C2 reuses those carriers for
  remaining `OffHeapTerm` families and timer, distribution, ETS, persistent,
  native-inbox, socket, resource, configuration, and other durable owners, then
  selects sharing, integration, adoption, and placement policies. Native
  statepoint and code-lifetime integration remain later verticals with named
  deletion prerequisites.
- Current proof bridges that contain an owning `Term` remain useful inventory
  and classification evidence, but must be replaced before production use.
- This decision changes maintainer architecture only. No current public or
  BEAM-observable behavior changes until a functional migration lands with its
  required documentation and differential evidence.
