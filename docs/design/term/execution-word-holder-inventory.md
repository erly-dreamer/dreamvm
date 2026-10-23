# Execution-word holder and detachment inventory

Status: Selected by the
[runtime architecture ceiling-removal plan](../../plans/runtime-architecture-ceiling-removal.md).

The logical ownership cut is implemented. Current RegionSet storage uses safe
initialized buffers and typed cold records; ADR 0049's raw coallocated kernel
is retired. Its physical choices and unsafe exception are not current authority.
The current [Term scope](../../crates/dreamvm-term.md) owns storage contracts.
Slice 5b uses only `Heap(ExecutionWord)` and no dormant attachment arm;
5c may later select and atomically introduce a heap-or-attached schema. A
valid BEAM graph cannot be rejected at a migrated or durable boundary. Slice
5b converts this inventory's entire reachable cut, including spawn,
distribution, ETF, timers, scheduler I/O, ETS, persistent terms, ports,
sockets, native inboxes, resources, configuration, tracing, registries,
public and host replies, operands, literals, metadata, debugger, loader, and
code-server state. No generic `OffHeapTerm`, owning-`Term` carrier, or
conversion authority survives for C2; C2 may optimize canonical Fragment
policy only. Rows below that retain a candidate choice, reserve an attached
5b arm, defer a durable holder to C2, or permit valid-graph rejection are
superseded. Holder names and the complete connected cut remain authoritative.

Current holder coverage and exact private contracts remain useful. The
[joint delivery plan](../../plans/runtime-architecture-ceiling-removal.md)
owns new work and physical choices; pre-cut tables below are historical
coverage rationale, not instructions to recreate removed carriers or a gating
sequence. New prepared holders reuse current owners and visitors where possible.

## Purpose

This inventory is the C0 authority for every durable place that can retain a
BEAM term, every boundary that detaches or copies a graph, and every temporary
bridge on the path to the private `ExecutionWord`. It complements
[ADR 0041](../../decisions/0041-separate-execution-words-from-term-ownership.md)
and the
[term and heap migration design](term-heap-kernel-migration.md).

The selected production ownership law below describes current authority.
Pre-cutover holder tables and implementation notes retain the deletion
rationale as history; their old source paths and selectors are not live APIs.
Current connected producer and consumer contracts are recorded in the
production cutover inventory and owning crate scopes.

The exact atomic Slice 5b code cut and its selected B5 physical disposition
are recorded in the
[Slice 5b production cutover inventory](slice-5b-production-cutover-inventory.md).

## Selected ETS ownership transfer

The original `give_away/3` operation holder retains its table receipt and
recipient identity. Its arbitrary gift occupies the existing inventoried
heir-data root until complete-root detachment installs a canonical owned
source. Ownership publication moves that source and the captured original
recipient ingress into the preadmitted ETS retirement token. Ordinary return
and caller termination consume the same token offlease, publishing the exact
transfer notification before independently retiring source owners. This token
contains no process-word root or second table authority.

## Selected ETS neighbor lookup

The original ETS operation holder retains the immutable raw navigation cursor,
its selected bucket or ordered-node object cursor, and independently owned
key and object roots. Resident anchor and candidate words occupy the existing
inventoried key roles until selection. Output reservation precedes cursor
replacement, and result planning precedes source withdrawal. The prepared
result uses the existing complete-root import. Cancellation and completion
retire both cursors through the same postlease cohort, with no fresh table
snapshot or second result owner.

## Scope and exhaustiveness

A holder belongs here when it can retain a term across an expression,
instruction, scheduler slot, process stop, queue operation, callback, thread
handoff, module generation, or public call. Short-lived local variables are
covered by the durable holder or boundary that supplies them.

The compile-time tripwires are:

- `MigrationTermFamily`, which exhaustively names the selected B5 admission
  families; the old `Boxed` owning-term classifier is retired;
- `RootCategory::ALL` and `RootInventory`, which classify process roots;
- the exhaustive process, task, inbox, and timer owner splits used to build a
  `RootScope`;
- the generated-native feature matrix, which checks the ordinary selected ABI;
  and
- the family and bridge tables below, which name deletion prerequisites.

Adding a term-bearing field, detached owner, owner slot, manifest kind, native
spill, code literal store, or transfer path requires an inventory update. A
zero-root classification is an executable claim about ownership, not an
exemption from this inventory.

## Current ownership law

The old owning `Term`, generic `OffHeapTerm`, and migration selector are
deleted. Every running and stopped term slot holds a
private inert `Copy`, no-drop, `Send + Sync` `ExecutionWord`.
`ObjectStorageWord` has the same inert auto-trait law. Neither word grants
projection, provenance, lifetime, root, or mutation authority. One
process-owned `RegionSetOwner` lives inside `ProcessHeap` and owns its process
spaces, attachments, descriptors, roots, and manifests. Fragments and exact
literal owners own detached storage. A deferred family survives only in an
owner-level descriptor.

The ordinary `ProcessHeap` embeds the sole B5 `RegionSetOwner`; the scheduler
qualifies execution roots through `RootInventory` and the original `RunLease`.
Canonical Fragment and named owners govern escaped values.

## Historical precursor and holder dispositions

The following notes retain the pre-cutover progression and deletion rationale.
They do not describe current production admission, ownership, or selectors.
The historical migration state stopped before that physical join. Completed Slice 4
contains the private term-only owner core and its publication marker. The
Slice-4 attachment carrier is deleted, along with its prototype direct spaces,
lazy cold directory, guarded append-only attachment, borrowed projection, and
immediate tuple-and-cons scan. Repository history retains it. Both Slice
5a packets are complete: the
representation-neutral category seal has exact ranges and retained typed
zeros, while its owner-bound adapter shallow-validates `ExecutionWord` roots
through one weak-only scan stamp and a non-escaping higher-ranked authority.
Neither packet traces graph interiors or grants collection completion,
quiescence, retirement, or reuse. The owner is not embedded in `ProcessHeap`
and has no production or mailbox consumer. Slice 5b atomically replaces the
legacy heap authorities with this owner; no optional or parallel sidecar is
allowed.

The inactive term-only owner now has one private Fragment copy transaction for
portable immediates, tuple, cons, finite float, canonical bignum, dormant Fun,
VM-local and ordinary External `Ref`/`Port`/`Pid`, self-describing NativeRecord,
structurally sealed flat-map and topology-neutral raw-HAMT pair carriers, and
validated Binary/BitBinary, Resource, and MagicRef graphs. Both Fragment map
forms copy through the shared semantic schedule into canonical-at-build
resident children of any checked size. Inline binary windows remain direct.
Each joined leased locus receives one fresh B5 support slot without pointer
deduplication.
Each joined Resource locus receives one fresh cold `0x87` descriptor and
qualified `INITIAL` slot, preserving exact Arc identity and state without
invoking explicit close.
The physical B5 family table also admits one private cold `0x84` MagicRef
descriptor. It retains the complete constructible `Ref` provenance and
`MagicPayload`, including an optional save hook, while invoking neither save
nor recovery. The private MagicRef Fragment carrier and copy join preserve the
same shell and locus law. A central `MagicPayload` terminal firewall protects
the final opaque-program owner edge; B5 and Fragment add no separate
Magic-specific incident attribution. A restricted manifest join also lets the
private Store copy only a same-VM Internal MagicRef numeric shell into ordinary
reference semantics. It adds no direct or additional per-Magic payload edge
beyond the existing retained Fragment manifest and invokes no save or recovery.
Ordinary External identities retain an exact same-locus node-incarnation owner
through copy, relocation, collection, rollback, and retirement. External
MagicRef provenance rejects during complete semantic validation before hashing,
comparison, or publication. This record has no production holder consumer.
The inactive Binary/Resource/MagicRef/ordinary-External Fragment copy builds a complete
replacement B5 allocation and rewrites only the explicitly supplied
destination and exported roots. That proves full-locus alias preservation,
consuming transfer retirement, inhabited-space replacement, and failure
identity for this closed family cohort. The evidence does not prove that
`RootInventory` supplied every runtime root and has no process, mailbox,
holder, or other production consumer.
The atomic holder conversion and exhaustive root join therefore remain open.
PersistentRoot now admits same-VM local identity shells, manifest-joined
ordinary External identity shells, joined local MagicRef shells, NativeRecord,
structurally sealed flat-map and topology-neutral raw-HAMT pair carriers, and
Binary/BitBinary through its private semantic kernel. It retains only local
identity numeric fields or an exact Fragment owner edge, mints no identity or
map authority, rejects external MagicRef provenance and foreign-VM roots, and
rejects a deferred record descendant.
Resident descriptors use `ResidentChildren` execution-word slots. Immutable
descriptors use `ImmutableChildren::Fragment` or
`ImmutableChildren::Literal`; Fragment ranges contain
`FragmentStorageWord`, never `ExecutionWord`. Each immutable range is
co-located in the descriptor's exact recorded owner; a descriptor cannot pair
the range with another owner or recover it globally. No descriptor payload may
contain `Term`, `OffHeapTerm`, `Any`, or a direct process pointer. HAMT maps use
a detached-only `PersistentMapStore` whose keys and values retain portable
immediates, independently retireable sealed Fragment roots including flat
maps, or opaque direct same-VM nested Store roots. Its semantic
adapter admits joined legacy Resource identity through a pointer-only borrow,
joined local MagicRef identity through a copied numeric-only view, and ordinary
External identity through a lifetime-bound metadata view. A
bit-only joined binary view and neutral complete-manifest lease census expose
neither the binary owner nor generation policy; the B5 HAMT descriptor supplies
that policy. The Store adds
no additional `ResourceRef` edge or direct per-Magic payload edge; the Store
retains each only through its existing Fragment backing and manifest. External
MagicRef provenance rejects during complete semantic validation before
hashing, comparison, or publication. The Resource and MagicRef Fragment
sources remain test-only, and production integration of those sources remains
open.
Default iteration uses a bounded cursor; caller-owned ordered materialization
retains only roots or positions. Each immutable Store version owns an
ownerless representation lineage: Flat versions retain physical ordinals,
while HAMT versions derive current semantic order. Private whole-Store
comparison and mixed direct or Fragment map-key semantics use one iterative
operation-scoped engine. It prepares each transient schedule once, accounts
and clears transient Store and Fragment edges, retains only selected-key
ownerless schedules across the bulk latch, and retains no transient schedule,
Store, or VM edge after returning. One shared transitive census
deduplicates Store, physical HAMT allocation, and Fragment identities while
counting independent manifest leases separately. Final nested retirement
consumes the HAMT graph through one safe worklist and does not recurse through
Store owners. A persistent key and independently replaceable value cannot
share one backing or manifest-retirement unit. Multi-root storage is limited
to one semantic lifetime unit. The selected persistent-term point boundary
preserves key and value as one ordered lifetime cohort and admits that exact
shared backing; ordinary Store insertion and replacement keep the
independent-root law.

The private B5 precursor certifies the RegionSet storage owner as
`Send + !Sync`. The certification is confined to the canonical storage module
and exhaustively checks every admitted in-allocation record and direct storage
word. The raw handle and partial draft do not move independently. Projection
and mutation require `!Send + !Sync` `TermScope`, `TermRef`, RegionSet
execution or collection authority, and later `RunLease` values. C3 may move a
resident only after a consuming quiescence transition publishes all roots and
continuations and removes or pins thread-affine attachments. This inventory
records that dependency and does not claim C3 integration.

`RegionSetOwner` replaces the current `ProcessHeap` young and old vectors and
old `HeapRegions` authority in C1 slice 5b. It is never an additive sidecar, a
`ProcessRareState` member, or storage recovered through a scheduler or PID
table. Fixed process spaces are hot. Descriptors use lazy paged cold storage.
Owner generation, scope epoch, and per-slot `DescriptorSlotGeneration` are the
three distinct nonzero, nonwrapping 5b authorities.

Exclusive owner or collection authority installs one complete qualified
descriptor payload while its slot is unreachable, assigns or advances that
slot's `DescriptorSlotGeneration`, and only then permits a reference to it.
Projection revalidates all three clocks plus payload kind, bounds, exact object
start, and shape. A reference owns no receipt. `RegionAttachment`, attachment
occupancy, attachment generations, publication guards, and attachment-specific
ownership remain 5c concerns with no implementation. Slice 5c may extend the neutral slot
generation only after selecting its attachment schema from fresh evidence.

`TermDomainState` coordinates owner and scope generations and terminal state.
It never owns, discovers, or projects process RegionSets. Teardown
nonblockingly seals new owner, scope, and descriptor-slot admission. Each
scheduler drops its `ProcessHeap` values, embedded `RegionSetOwner` values, and
local term stores before releasing its scheduler lease. If 5c later selects a
publication guard, its accounting and nonpanicking release law join this same
lease protocol. The final lease terminalizes the term domain exactly once; the
identity owner terminalizes only afterward.

Public and transport boundaries use distinct exact owners. `OwnedTerm` is a
portable immediate or shared sealed Fragment root. `DetachedTerm` is a
move-only portable immediate or unique sealed Fragment root. Neither is an
execution holder or an `OffHeapTerm` wrapper.

## Historical running and stopped execution holders

| Pre-cutover holder | Pre-cutover ownership and root law | Selected authority | Deletion or conversion prerequisite |
| --- | --- | --- | --- |
| `dreamvm_term::Term` | The word owns its tagged payload; clone and drop perform family work. Raw words are `!Send + !Sync`. | Private `ExecutionWord`; ownership moves to `RegionSetOwner`, Fragment, literal, or manifest. | Every execution holder uses the word; each family has a flat form or owner descriptor; the old owning clone and drop paths are deleted. |
| `dreamvm_gc::ProcessHeap::{young, old, regions}` | The safe backend retains `Vec<Term>` snapshots. The arena backend separately owns `HeapRegions`, stable boxed owners, and a ledger. | Exactly one `RegionSetOwner` embedded in `ProcessHeap`, with fixed process spaces and lazy paged cold descriptor slots. | C1 slice 5b atomically replaces both vectors, `HeapRegions`, the zero-sized witness, and parallel manifest storage. It proves the complete trace plus descriptor retirement and reuse without adding a sidecar. If 5c selects attachment, it separately extends tracing, quiescence, receiver-exit cleanup, retirement, reuse, and density evidence before opening that schema. |
| `dreamvm_gc::Rootset` | Retains completeness-marked mutable `Term` slots for collector rewriting. The scheduler's sealed path reuses one `Vec<Option<&mut Term>>` allocation after rejecting holes. | `root-inventory-adapter-v1` yields mutable `ExecutionWord` slots. | V1a converts every provider and collector entry together; no independently assembled owning root set remains. |
| `dreamvm_sched::root_inventory::{RootScope, RootInventory, LegacyRootsetAdapter}` | `RootInventory` is the production classification authority. Its representation-neutral seal now verifies exact category-major ranges and retained typed zeros; `LegacyRootsetAdapter` only converts that seal to the current Term-based `Rootset`. | `RootInventory` remains authoritative and gains the versioned execution-word adapter under an abstract exclusive execution/collection authority. | V1a deletes `LegacyRootsetAdapter` after running, hibernate, taskless, and native-zero count and poison proofs pass. C3 later makes `RunLease` the sole authority mint without changing the adapter. |
| `dreamvm_interp::ProcessImpl` X registers and Y stack | `x_regs` and `y_stack` retain owning `Term` values. | Process-resident `ExecutionWord` banks under `RegionSetOwner` and the exclusive execution authority. | V1a converts both banks, their live extents, hibernate shapes, and every opcode accessor using the compatibility authority; C3 later replaces only that mint with `RunLease`. |
| `ProcessImpl` dictionary, exception, pending apply, yielding BIF, caught stacktrace, and pending exception | These fields retain `Term`, `Exception`, or continuations whose own fields contain terms. The interpreter's `gc_root_authorities` split enumerates them. | `ExecutionWord` fields named by `RootInventory`; yielding words live in the interpreter-owned generational slab and continuations retain only `YieldingRootId` values. Other owner-only state remains behind typed authorities. | V1a converts the complete arbitrary-term state and proves every lifecycle variant. |
| `ProcessImpl::resident_persistent_term` | The selected interpreter retains one generation-stamped operation, destination, exact call owner, and bounded source, snapshot, measurement, or result state across scheduler slots. | One `ResidentPersistentTermDetach` root category covers the live words in an operation-derived `[key]` or `[key, value]` cohort detach. Every nonterminal stage retains the same request. Point mutation consumes a prevalidated target and has an infallible post-table publication tail. | This boundary has no per-argument detach lane or raw source word. Success, `badarg`, fatal containment, and process teardown each consume the holder once; hibernate requires it to be empty. |
| `ProcessImpl::selected_trace_pattern_compile` | The selected interpreter retains one generation-stamped trace-pattern plan and its bounded source-detach or compiler state across scheduler slots. | One `ResidentTracePatternDetach` root category covers the live X1-derived source cohort until the owned compiler consumes it. Collection refreshes the session, and the registry remains unchanged until compilation and generation revalidation succeed. | This boundary has no raw X1 source installer or synchronous scheduler detach. Publication, rejection, fatal containment, and teardown consume the holder once; hibernate requires it to be empty. |
| `ProcessImpl::resident_lexical_semantic` | The selected interpreter retains ordinary pair or hash operands and admitted Hybrid descendants while their bounded semantic operation spans slots. | One `ResidentLexicalSemantic` root category owns those words beside a source-free semantic workspace. Running collection rewrites the roots and refreshes publication-relative bindings without replaying the schedule. | Every value, branch, exception, service failure, cancellation, and process terminal clears the holder once; hibernate requires it to be empty. |
| `ResidentStatelessBifCohort::once_terminal` | The selected counters callbacks and costs must not replay when destination inventory refuses settlement. A completed `new/2`, `get/2`, or `info/1` may own an unpublished MagicRef-bearing result plan, while every decided error owns its exception shape. | One purpose-bounded terminal retains a portable `PreparedTermBuildPlan` or value-free `ExceptionSpec` in the existing resident stateless holder. Both variants contribute a typed zero to the execution-root inventory; no `RegionSetPinnedTerm` survives collection. The holder also records whether literals are already installed. | Success consumes the terminal after one destination publication. Retry restores it at the same IP without callback, cost, literal, snapshot, or allocation reconstruction. Abort, fatal exit, and teardown retire it once. Mutator success never parks: the callback installs exact prepared `ok` before the atomic update, then the scheduler publishes that word without a fallible build. |
| `dreamvm_error::Exception` and default-only `OffHeapException` | `Exception` owns reason, arguments, trace, and error-info terms. The default profile's `OffHeapException` duplicates the shape with `OffHeapTerm` for dirty transfer; the selected profile does not expose it. | Process exceptions use `ExecutionWord`; `OwnedException` uses `OwnedTerm` for every selected escaped term field. | V1a converts resident exceptions and the remaining default dirty or trap transfer together, then deletes `OffHeapException`. |
| `dreamvm_error` yielding BIF continuations | Continuation implementations retain `Term` fields and vectors and expose mutable roots. | Process-owned, non-`Send` continuations retain scalar or host-owned state and opaque `YieldingRootId` values. The interpreter-owned slab owns every word and contributes only occupied slots to `RootInventory`; async completion uses a separate resume recipe. | V1a migrates every retained term into the slab, proves identifier generation and occupied-slot scans, and removes the selected continuation word visitor. It does not fragment or reject yielding continuations. |
| `dreamvm_process::ProcessRareState` | Retains I/O option terms, pending dictionary writes, deferred builders, detached reply cells, fiber park state, and mailbox await state. | Resident values and deferred builders use exact `ExecutionWord` roots; signal reply cells use `DetachedTerm`; a parked mailbox await owns one move-only recipe with zero process-word roots; fiber reply and eval completions use the exact detached or owned forms below. It never stores `RegionSetOwner`. | V1a converts resident roots, reply cells, fiber fields, and suspension protocols together, including install failure, cancellation, and receiver-exit terminals. RegionSet authority remains in `ProcessHeap`. |
| `dreamvm_process::InboxEntry` | Resident messages and sequence-trace labels may own `Term`; staged entries own `OffHeapTerm`. `Inbox::visit_roots_mut` exposes resident heap-bearing slots. | Slice 5b stores exactly `Heap(ExecutionWord)`; staged values use canonical `DetachedTerm`. During selected BEAM receive, this payload remains the canonical `InboxMessage` root and an opaque scalar candidate selects it for removal; the interpreter register contains only a clause-match copy. Slice 5c may later select a heap-or-attached schema from fresh evidence. | Slice 5b converts every resident and staged path, preserves one ordered producer queue, and deletes the ownership Boolean and procedural detachment with no dormant attached arm. If 5c selects an attached form, it opens only after complete trace, quiescence, receiver-exit, retirement, reuse, and density proofs. |
| `dreamvm_process::{Signal, StagedSignal, StagedEntry, StagedToken}` | Reasons, request ids, labels, and messages use `Term` or `OffHeapTerm`; enqueue relies on `detach_payloads`. | Every term-bearing field uses move-only `DetachedTerm`; pid, port, reference, and atom identity fields stay typed identities. | V1a converts every arm exhaustively and deletes `detach_payloads`, raw constructors, and any second Fragment queue. |
| `dreamvm_process::TrapFuture` | An opaque `Send` future returns `Result<Term, Exception>` and may capture graph ownership that the root inventory cannot inspect. | A `Send` future returns only `TrapCompletion::Resume(Box<dyn ResumeRecipe + Send>)`. An owned return or exception remains inside the consuming recipe until destination installation. | V1a converts the central trap and generated dirty paths, then manual producers; old raw constructors fail compile and disappear without disabling traps. |
| `ProcessImpl::parked_direct_process_bif_trap` | The selected direct ProcessBIF lane formerly advanced the call IP and released its executable owner when installing an asynchronous future, leaving generic X0 completion to reconstruct the terminal. | One private non-`Send` holder pairs with the resident `TrapFuture`. It retains the exact ProcessBIF row, call and continuation coordinates, tail shape, prepared X0 destination, argument extent, and executable-generation borrow. Its arguments remain in the parked X prefix, so the holder contributes a typed zero root. | The selected `CallExt`, tail `CallExtOnly`, and tail `NifStartBifIntercept` producers arm before future visibility. Return, raise, recipe failure, refusal, cancellation, kill, close, postpublication containment, and teardown consume the pair exactly once. Fixed BIF and GC-BIF shapes cannot arm it. |
| `dreamvm_error::MailboxAwait` and mailbox resume state | The parked state is identity and scan-bearing, while wake resumes through a raw-term native continuation path; no exact recipe owner or terminal rollback law is frozen. | The process await state owns one move-only `MailboxResumeRecipe`. It contains no word or borrow, may own typed plain data and exact detached resources, and contributes zero mutable process-word roots. Match, timeout, or interruption consumes it under `ResumeContext`; cancellation or exit drops it; install or builder failure rolls back and releases once. | V1a deletes raw mailbox-result constructors and proves match, timeout, interruption, cancellation, process exit, await-install failure, builder rollback, cleanup, and exactly-once resource retirement without disabling awaits. |
| `dreamvm_error::DeferredMessageBuilder` | A non-`Send` process continuation retains `Term` fields and reports mutable roots. | Term fields are resident `ExecutionWord` slots with an exact immutable count and complete mutable scan. | V1a converts the builder in place and rejects opaque, detached, or uncounted term-bearing fields. |
| `dreamvm_process::FiberPark::MultiCall::{replies, server_down}` | Multi-slot gather state stores accumulated bare replies and monitor-down reasons as `OffHeapTerm`. | The parked process state owns move-only `DetachedTerm` carriers. Re-parking moves them; completion consumes through the resume builder; interruption, cancellation, exit, replacement, or drop retires unconsumed carriers once. | V1a converts both vectors, proves every normal, timeout, interruption, cancellation, exit, replacement, and failed-install terminal, and rejects cloning or an `OffHeapTerm` fallback. |
| `dreamvm_process::FiberDeliver::{EvalReturn, EvalRaised}` | One-slot eval completion stores a result, reason, and stacktrace as `OffHeapTerm`. | Eval return owns `OwnedTerm`; eval raise owns typed class plus `OwnedTerm` reason and stacktrace. The next poll consumes them; cancellation, exit, replacement, failed installation, or drop releases them once. | V1a converts all three term fields and proves return, raise, cancellation, process exit, replacement, failed resume installation, and exactly-once drop. |
| `dreamvm_process::SpawnIntent` | MFA arguments and failure payloads use detached `OffHeapTerm` values. | Spawn intent owns one or more exact Fragments and explicit identity capabilities. | Slice 5b converts every arm and proves spawn rejection, target death, and cross-VM classification. C2 may tune its Fragment policy only. |
| `dreamvm_sched::Task` and scheduler process storage | `Task` owns `ProcessImpl`; pool and process-kernel splits classify task, detached, and native roots. | One resident owns word banks and the `ProcessHeap`-resident `RegionSetOwner` under a non-cloneable `RunLease`. Scheduler storage never owns a RegionSet side table. | V1a converts term slots under a temporary authority minted from the existing exclusive mutable task/process boundary. C3 installs the resident and makes `RunLease` the sole mint without changing the word or root schema. |
| `dreamvm_interp::{LeafJitOutcome, UnwoundFrame}` | JIT results and unwound Y frames contain owning `Term` values. | Slice 5b removes or converts every reachable term-bearing carrier to typed exits, exact execution-word roots, canonical Fragment, or an exact named owner while generated execution is disabled. | The 5b cut deletes owning-term native admission and leaves no durable owning carrier. After C1, completed C3 with production `RunLease`, and minimum C5, the narrow new product adds process-owned spills under exact statepoint and binding authority before native admission resumes. |
| `NativeRecursionYieldState` and `NativeRecursionContinuation` | Current fields are numeric cursors and code metadata, so `RootInventory` classifies them as zero term roots. | Retain zero-root status only while the structs cannot capture an execution value. | Any term-bearing field requires a statepoint-root row and inventory update before landing. |

## Root categories

The pre-cutover `RootCategory::ALL` classification named these process-root
classes. The current exact seal and typed zero proofs are owned by
`dreamvm-sched::root_inventory` and its crate scope:

| Historical mutable categories | Historical zero-authority categories |
| --- | --- |
| X register, Y stack, dictionary key and value, caught stacktrace, exception, pending exception class and value, pending apply, yielding BIF, resident persistent-term detach, resident lexical semantics, active sequence-trace label, inbox message and label, deferred message, pending dictionary key and value, and I/O option | Opaque trap capture, opaque mailbox-await capture, detached process boundary, outbound distribution, timer payload, public call, attached Fragment, native statepoint, scheduler task boundary, native-fiber resume, and opaque native execution owner |

V1a converts every mutable category to `ExecutionWord`. Zero categories must
retain an owner-minted proof that they are detached, attached, identity-only,
or impossible in the selected lifecycle. Version 1 freezes
`RootCategory::NativeStatepoint` as
`Zero(NativeStatepointRootAuthority) | Dynamic(ExecutionWord slots)`. V1a can
mint only `Zero`; `Dynamic` remains unavailable until the post-term native
slice supplies descriptor-selected slots under the production `RunLease`.
V1a closes `OpaqueTrapCapture` with a producer-minted proof that the future
contains only one `Send` resume recipe, which may retain an owned completion
payload. It closes
`OpaqueMailboxAwait` with typed identity, deadline, cleanup, scan state, and one
process-owned move-only `MailboxResumeRecipe`. The recipe may own exact detached
resources even though the class has zero mutable process-word roots. Neither
proof permits a hidden execution word or borrow. Opaque native execution owners
remain blockers until the native statepoint vertical supplies an exact owned
or statepoint boundary.

The parked direct ProcessBIF continuation is not hidden inside
`OpaqueTrapCapture`. Its private type exhaustively exposes scalar call
coordinates and one thread-bound executable-generation borrow to the
interpreter's typed zero-root proof. The paired `Send` future remains the sole
opaque capture and cannot carry that borrow across threads.

## Term-family interiors

| Historical family or interior | Pre-cutover owner | Version 1 disposition | Deletion prerequisite |
| --- | --- | --- | --- |
| `ConsCell { head, tail }` | Per-cell box, slab owner, process arena, or detached atomic cell depending on allocation mode | Two adjacent `ExecutionWord` fields in a process block, or two adjacent `FragmentStorageWord` fields in a Fragment segment | V1a covers all list operations and removes legacy cons admission; V3 deletes slab and address-bit ownership. |
| `Boxed::Tuple` | Stable boxed owner containing a term vector | One object header plus flat `ExecutionWord` fields in process storage, or `FragmentStorageWord` fields in a Fragment segment | V1a covers all tuple operations and deletes the tuple owner descriptor and ledger seams. |
| `SortedMap(Vec<(Term, Term)>)` | Stable boxed map plus recursively owned keys and values | `DeferredFlatMapDescriptor` with count and order metadata plus `ResidentChildren` in `key0, value0, ...` order or exact `ImmutableChildren::{Fragment, Literal}` ranges; structurally sealed Fragment flat maps already copy to one canonical-at-build resident descriptor of any checked size | V1a deletes owning child payloads and proves exact scan order; the later family migration deletes the descriptor after public comparison, hash, ETF, mutation, retained-lifecycle input, and forced-GC proof. |
| `HamtMapStorage`, canonical key schedules, and current iteration snapshots | Shared `Arc` persistent storage with `Term` keys, values, and cached term vectors | Detached-only `HamtDescriptor` owning `Arc<PersistentMapStore>` plus an owner-local binary-lease generation; entries use inline portable immediates, independently retireable sealed Fragment roots including flat-map and topology-neutral raw-HAMT pair carriers, or direct same-VM nested Store roots; manifest-backed opaque Hamt markers recover the exact Store semantic source at any admitted Fragment depth; ordinary External identities retain one exact manifest owner through those Fragment roots; both Fragment map shapes normalize to canonical resident map children; each Store version retains Flat physical ordinals or derives HAMT current semantic order; default iteration uses a bounded cursor; caller-owned ordered materialization retains roots or positions; one iterative engine supplies representation-neutral map hash and equality plus representation-owned order; rooted resident Hybrid pair and hash operations reuse that engine across bounded work and collection; and one transitive neutral census feeds B5 tracing | V1a deletes all shared `Term` storage and current iteration snapshots, proves independent old-value retirement under retained keys, and closes the production `HamtMapStorage` source-node adapter, public map semantics, attached reads, production holders, and cross-VM recanonicalization without whole-map rebuild. |
| `FunClosure::env` | Stable boxed fun with `Vec<Term>` environment | Private structural Fragment Fun metadata plus ordered fields, and a value-only `ResidentFunDescriptor` with `ResidentChildren` in environment order. Neither carrier owns callable, loaded code module, or native authority. | The private Fragment, Store, and B5 boundary is complete for local and external dormant values. V1a still converts production holders and public construction, projection, ETF, and cross-VM rebuilding before deleting the stable owner. Invocation acquires its separate CodeServer lease only at the admitted call route. |
| `NativeRecord::fields` | Stable boxed record with term fields | `DeferredNativeRecordDescriptor` with metadata and field names plus `ResidentChildren` in definition order or exact `ImmutableChildren::{Fragment, Literal}` ranges | V1a deletes owning child payloads and proves exact scan order; the later family migration deletes the descriptor after comparison, hash, ETF, atom-order, reload, and forced-GC proofs pass. |
| Big integer and float | Stable owning box | Header plus inline scalar or digit words | Arithmetic, comparison, formatting, ETF, allocation, and forced-GC evidence delete their descriptors. |
| Pid, port, ref, and magic-ref shell | Stable box retaining canonical identity or `VmIdentityDomain`; magic values retain a payload | Fixed header words plus exact identity and magic leases where needed. The private Fragment, Store, and B5 path is complete for ordinary External Pid, Port, and Ref identities, while External MagicRef remains rejected. | V1a still converts production holders and public construction, ETF, routing, and cross-VM rebuilding before deleting the stable owner. |
| Binary, bit binary, and match context | Stable shell retaining shared backing and windows; match context is mutable | Shallow header plus exact binary lease; match context remains unique or pinned | Window, sub-binary, matching, suspension, final-release, and forced-GC proofs pass. |
| Resource | Stable shell retaining `ResourceRef` or native generation lease | Shallow header plus exact resource manifest lease | Close, finalizer, panic, reload-generation, and destructor-once proofs pass. |

Every term-bearing process object field uses `ExecutionWord`; the corresponding
cons, tuple, or other object field in a Fragment uses `FragmentStorageWord`.
Headers and non-term scalar payload words use their exact object-storage form.
No Fragment segment stores `ExecutionWord`, and no process block interprets a
`FragmentStorageWord` as running storage.

Every deferred row uses a typed owner descriptor. No owning legacy payload is
stored after an object header in a process block or Fragment segment. The
descriptor itself also stores no `Term`, `OffHeapTerm`, `Any`, or raw process
pointer. Its term-bearing children are exactly `ResidentChildren` word slots or
a sealed `ImmutableChildren::{Fragment, Literal}` range co-located in the
descriptor's exact recorded owner. The HAMT row is the detached-only
persistent-root exception and exposes no mutable process slots.

## Detached and durable holders

| Pre-cutover holder | Pre-cutover boundary and owner | Selected authority | Deletion prerequisite |
| --- | --- | --- | --- |
| `dreamvm_term::OffHeapTerm` | Deep-copies heap-backed structure into a detached per-node graph and certifies `Send + Sync`. | `OwnedTerm` for public shared ownership, `DetachedTerm` for unique signal transport, or an exact subsystem Fragment owner. | Slice 5b converts every reachable row, then deletes the runtime type, generic conversions, and ambient atomic allocation. C2 retains no compatibility owner. |
| `dreamvm_ir::{Operand::Literal, Instruction::SelectVal, DreamModule, ModuleMetadata, RecordFieldDef}` | Lowering detaches literals and metadata into `OffHeapTerm`; an `Arc<DreamModule>` owns one code generation. | Exact literal Fragment or immutable literal owner. In the later native product, `CodeBinding` leases that exact code-server-owned literal owner without becoming its term representation or generation authority. | Slice 5b converts complete family materialization for literals and metadata. The code-lifetime vertical later proves current/old generation, reload, purge, and stale-ticket behavior without retaining an old term owner. |
| `dreamvm_code_server::{PendingModule, ModuleEntry, CodeServer}` | Current, old, and pending generations retain `Arc<DreamModule>` and therefore detached literals. | From 5b through the interpreter-only pre-C5 era, the code server owns generation lifecycle and each exact module/literal owner. A later service `CodeBinding` leases that literal owner and compatible text; activations and continuations own `CodeBindingLease`. The binding owns neither generation lifecycle nor literal storage. | Slice 5b converts pending, current, and old literal holders. Later code-lifetime work covers code-server capability minting, service binding publication, activation leases, reload, soft and hard purge, and shutdown. |
| `dreamvm_ets::Stored`, hash shards, `OrderedKey`, and AVL nodes | Tables retain detached keys and objects in `OffHeapTerm`; lookup copies into the caller's arena. | Table-owned Fragments or an ETS-specific exact store using the same Fragment and manifest contracts. | Slice 5b proves copy-on-insert/read, set and bag equality, ordered-set numeric ordering, fixation, traversal, and table teardown. C2 may tune storage policy only. |
| ETS compiled match-spec source, IR literals, TLS bindings, and cache | Source/cache owners are detached, while compiled patterns, expressions, and binding slots retain ordinary `Term`. | Exact table or compiled-program owner with Fragment-backed literals; invocation bindings are process `ExecutionWord` roots. | Compile, cache eviction, magic-ref recovery, execution, exception, and cross-VM proofs cover every literal and binding slot. |
| `PersistentTermTable` maps and snapshots | The default table retains `OffHeapTerm` keys and values. The selected table retains one immutable same-VM Store version and version-bound cursors. | Selected point writes consume an ordered two-role `OwnedTermCohort` for key then value. Those roles may share one qualified Fragment backing because they are admitted as one lifetime unit. Ordinary Store APIs continue to require independently replaceable roots. Reads import owned results into the caller heap. | The selected persistent-term egress boundary covers put, put_new exact equality, get/all copy behavior, replacement, erase, memory accounting, collection retry, and table teardown. C2 may tune immutable-store policy only. |
| `dreamvm_timer::LiveTimer` | Destination and message are detached `OffHeapTerm`; `TimerRootAuthority` claims zero mutable roots. | Timer owns exact Fragment payloads and identity capabilities. | Slice 5b proves cancel/fire races, exactly-once delivery or retirement, scheduler movement, and VM teardown. C2 may tune carrier policy only. |
| `dreamvm_resources::Resource` and native resource allocations | `Arc` or exact native generation/type leases own external state. Resource state can retain detached values. | Manifest resource leases remain external to word storage. | Resource descriptors and manifest entries prove close, finalizer, panic, generation reload, and destructor-once behavior. |
| `CrossSchedSignal` and reply cells | Cross-scheduler queues retain `OffHeapTerm` messages, reasons, ids, results, and dictionary-key requests. | Every term-bearing field uses move-only `DetachedTerm`; identity fields and reply capabilities remain typed. | Slice 5b converts every variant and proves FIFO, priority, cancellation, owner death, migration flush, unique retirement, and receiver heap-copy installation. If 5c selects attachment, it additionally proves receiver attachment and exit cleanup. |
| Parked fiber multi-call and eval delivery | `FiberPark::MultiCall` retains detached replies and server-down reasons; `FiberDeliver` retains eval result, reason, and stacktrace through `OffHeapTerm`. | V1a uses `DetachedTerm` for the multi-call accumulator and exact `OwnedTerm` completion fields for eval delivery, with one consuming or drop terminal per owner. | Convert with the process signal and suspension boundary, exercise every terminal, then delete all fiber-side `OffHeapTerm` fields before V1a completes. |
| `DistEvent` and distribution inboxes | VM-local queues retain detached message, trace, exit, monitor, and request values. | Distribution ingress owns source-classified Fragments until heap-copy installation or retirement. | Slice 5b plus ADR 0040 prove wire provenance, peer binding, node down, queue drain, and two-VM isolation. C2 may tune placement only. |
| `NativeMessageInbox` | Pid and registered-name messages retain `OffHeapTerm`. | Per-VM inbox entries own canonical Fragments or an exact named inbox owner. | Slice 5b converts production and fallback paths and proves registered-name resolution, target death, and VM teardown. C2 may tune the carrier only. |
| `SocketDeliveryRegistry`, pending deliveries, and `SocketMessage` | Registrations retain socket terms; framed payloads and scheduler-side builders mix detached and resident terms. | Registry owns bytes/resources; scheduler conversion builds a Fragment or resident result under an explicit call scope. | Slice 5b covers active/passive transitions, deferred HTTP builders, cancellation, close/error ordering, and registry teardown. C2 may tune construction and placement only. |
| Native trap resume and result records | Scheduler-side trap send state and results retain `Term` or `Exception`. | The sole `TrapCompletion::Resume` arm owns a consuming `Send` recipe. That recipe may retain `OwnedTerm`, `OwnedException`, typed data, or exact detached resources until `ResumeContext` installs the terminal. Resident words appear only after validated re-entry. | V1a converts central native-trap and generated dirty producers, then manual producers, and proves cancellation, stale re-entry, exactly-once retirement, and no resident capture. |
| Public `OwnedTerm` and the Rustler-shaped call arena | `OwnedTerm` currently wraps detached ownership; the call arena retains owning `Term` roots behind branded handles. | `OwnedTerm` is exactly a portable immediate or shared sealed Fragment root; `TermScope`, `TermRef`, `BifArgs`, and `TermBuilder` provide the branded call facade. | V1a deletes raw and old-owner conversions and ambient construction, then proves borrow, copy, explicit share, allocation, nested return, panic, cross-VM rebuild, and thaw-time collection. |
| VM settings containing term values | Cold configuration may retain `OffHeapTerm`, such as error logger format depth. | VM-local owned Fragment or a typed scalar configuration. | Slice 5b converts each term-bearing setting and VM teardown path. |

## Detachment and transfer frontiers

| Frontier | Current operation | Required replacement contract |
| --- | --- | --- |
| Process-to-process send | Detach or destination-copy the sender graph, then stage or install it in the receiver inbox. | Build one self-contained Fragment and preserve sender observation and selective-receive ordering. Slice 5b copies into the receiver heap before resident publication. Slice 5c may attach before publication after its authority proofs pass. |
| Signal enqueue | Mutate `Signal<Term>` in place through `detach_payloads`. | V1a constructs the exhaustive typed signal with move-only `DetachedTerm` before queue admission; identity-only fields remain typed identities. |
| Cross-scheduler signal handoff | Put `OffHeapTerm` into `CrossSchedSignal` and reply cells. | V1a moves `DetachedTerm` with the record through the one ordered producer queue; a raw execution word never crosses alone. |
| Other cross-thread subsystem handoff | Put `OffHeapTerm` into native, timer, socket, distribution, ETS, persistent-term, or resource-retained storage. | Slice 5b moves exact Fragment or named-owner authority with each record and proves its subsystem lifecycle. C2 changes policy only. |
| Trap, async, dirty, and fiber suspension | Capture or return `Term` through opaque futures and continuation objects; fiber park and delivery fields retain `OffHeapTerm`. | V1a returns one consuming recipe that owns an owned result graph or typed `Send + 'static` data and exact detached resources; converts the named fiber fields to detached or owned completion; and keeps yielding words in the interpreter slab behind `YieldingRootId` values. |
| Mailbox await resume | Resume a parked native path with a raw mailbox term or state-returning shortcut. | V1a makes the process await state own one move-only recipe with zero process-word roots. Match, timeout, or interruption consumes it through `TermBuilder`; cancellation or exit drops it; await-install or builder failure rolls back and releases every resource once. |
| Spawn | Retain detached arguments or failure terms in `SpawnIntent`. | Spawn record owns exact Fragments and transfers or retires them once. |
| ETS insert and read | Detach into the table; copy out to the caller arena. | Table acquires a self-contained Fragment or exact store entry; read explicitly builds in caller storage. |
| Persistent term put and get | Default execution detaches each write into the sharded table and copies each read. Selected execution retains one resident request while it detaches an operation-derived source cohort or imports a version-bound result. | The selected owner acquires or replaces one immutable Store version. A write preserves key then value in one cohort, including shared backing; a read builds in caller storage. The point target is validated before table mutation, and its post-table process publication is infallible. |
| Timer start, cancel, and fire | Timer retains detached destination and message. | Timer owns one Fragment capability through exactly one fire, cancel, or teardown result. |
| Module lowering and code publication | Detach literals into `DreamModule`; JIT copies Terms into materialization stores. | The code server owns generation lifecycle and the exact literal owner. A later service binding leases that owner and text; native activations retain `CodeBindingLease`, not a raw address. |
| Public owned conversion | Detach a raw `Term` into `OwnedTerm`. | Copy from scoped `TermRef`, seal a call or detached Fragment, and expose only a portable immediate or shared sealed Fragment root. |
| Cross-VM movement | `transfer_term_to_vm` rebuilds identities and graph storage, with an `OffHeapTerm` wrapper for detached input and output. | Destination factory externalizes known-source Internal identities, reacquires leases, builds a destination Fragment, and never reinterprets a source owner slot. |

Slice 5b implements the complete `fragment-v1` build, seal, unique and explicit
shared ownership, movement, heap-copy installation, cancellation,
exactly-once manifest release, and retirement law for every valid graph at
every frontier in this table. It deletes runtime `OffHeapTerm` and cannot mint
or use `AttachedFragment`. Missing family or scanner coverage blocks the cut
rather than rejecting a valid graph. If 5c selects attachment, it adds
retention and attached retirement after the complete trace, quiescence,
receiver-exit, reuse, and density proofs. C2 reuses only already-correct
carriers to optimize sharing, integration, adoption, chunking, and placement
policy.

## Native and code-material holders

| Pre-cutover holder | Pre-cutover law | Selected law and deletion gate |
| --- | --- | --- |
| `dreamvm_jit_cranelift::JitFrame` | Raw `*mut Term` X/Y banks and exception pointer form the private ABI. | Uses `ExecutionWord` banks only after the exact statepoint and private ABI versions agree; V1a rejects entry. |
| `JitScratch` and unwind storage | TLS scratch owns `Vec<Term>` and `Vec<UnwoundFrame>`; deopt clones owning values. | Process-owned compact spill and typed exit records contain `ExecutionWord`; no clone/drop movement remains. |
| `MaterializationStore` | Owns boxed `Term` literals and case tables and publishes projected raw addresses. | Exact code-server literal owner leased by a service `CodeBinding`; raw material pointers are never lifetime authority. |
| `CodeBindingGroup`, compiled functions, `JitCache`, and retired graveyard | Per-scheduler compiler state owns text and some binding material; raw-address registry and graveyard extend lifetime. | The VM-local service owns shared text and its binding directory, the code server owns generation lifecycle and the exact module/literal owner, and activations or continuations own exact binding leases. Delete per-scheduler duplication, raw-address lookup, and graveyard after reload/purge proofs. |
| `dreamvm_native_statepoint` schema | Version 1 statically describes term words and canonical locations but is not runtime-bound. | Runtime admission certificate names the same execution-word, root-adapter, private ABI, and code-binding versions and is independently verified. |

No generated path is admitted because it does not itself construct a migrated
family. Arbitrary arguments, literals, helper results, exceptions, returns,
spills, and side exits can carry any family.

## Temporary bridges and deletion owners

| Historical bridge | Pre-cutover value | Owner | Delete or replace when |
| --- | --- | --- | --- |
| Private `ExecutionWord`, safe proof backend, and term-only owner core | Freezes the selected bit encoding, strict-provenance projection, stale-ticket rejection, complete-scan reuse premise, inert-word `Send + Sync`, safe-owner `Send + !Sync`, and thread-bound projection and mutation authority without a production mint. Slice 4 joins the marker, two prototype direct spaces, lazy cold directory, guarded sole-owner Fragment attachment, nonowning capability, borrowed projection, and immediate scan in one private move-only owner. Both 5a packets are complete: the category seal supplies exact ranges and retained typed zeros, and the owner-bound adapter supplies weak scan identity plus shallow exact-owner word admission while keeping `Term` holders. | `dreamvm-term`, `dreamvm-gc`, and `dreamvm-sched` | Bind the completed adapter, words, and owner through the atomic 5b `ProcessHeap` replacement, convert every holder, and keep every proof-only constructor unreachable from production. |
| `LegacyProcessTerm` and `LegacyDetachedTerm` | Move-only wrappers around current `Term` and `OffHeapTerm`. | `dreamvm-gc` | Replace, rather than embed, them with closed RegionSet or immutable-range descriptors and typed manifest leases before a production word constructor. |
| Zero-sized migration witness in `ProcessHeap` | Proves feature composition without changing layout or production storage. | `dreamvm-gc` | C1 slice 5b replaces it, the young and old vectors, and `HeapRegions` with one real `RegionSetOwner`. No additive sidecar survives. |
| `LegacyRootsetAdapter` | Consumes the verified representation-neutral category seal and reuses its allocation as a `Rootset<'_>` of mutable `Term` slots. It no longer classifies or counts roots. | `dreamvm-sched` | Delete the Term-only consumer when 5a's owner-bound `ExecutionWord` adapter enters the atomic 5b holder conversion. |
| V1a exclusive-access compatibility mint | The current scheduler already has an exclusive mutable task/process collection boundary, but not C3's final resident or production `RunLease`. | `dreamvm-sched` and `dreamvm-gc` | Mint the abstract root-adapter authority only from that borrow during V1a. C3 makes `RunLease` the sole mint and deletes this bridge without changing `root-inventory-adapter-v1`. |
| `external_manifest` nucleus | Proves typed consuming lease ownership and cold conservation counters. Slice 4 privately consumes the unique Fragment precursor and publishes one manifest, backing, root group, and identity as a complete occupied RegionSet slot. No production descriptor or carrier consumes it. | `dreamvm-term` | Slice 5b binds it to every descriptor, Fragment, literal, public owner, signal, suspension, and durable subsystem owner. C2 changes policy only. |
| `OffHeapTerm` | Certifies a detached graph using the current per-node owner representation. | `dreamvm-term`, with boundary owners in each subsystem | Slice 5b converts every named holder, then deletes the runtime type, generic conversions, and atomic allocation mode. |
| Raw public and native conversions | `from_raw`, `into_raw`, `from_off_heap`, `into_off_heap`, owning argument slices, and ambient arena construction bridge current callbacks. | `dreamvm-term`, `dreamvm-nif`, `dreamvm-bif-traits`, and `dreamvm-etf` | V1a installs `TermScope`, `TermRef`, `BifArgs`, `NativeCall`, and `TermBuilder`, then deletes every raw or old-owner escape. |
| Procedural signal detachment | `Signal::detach_payloads`, mixed `Term` and `OffHeapTerm` staging records, an ownership Boolean, and manual reply-cell conversion encode ownership by convention. | `dreamvm-process` and `dreamvm-resources` | Slice 5b converts every term-bearing arm to `DetachedTerm`, installs exactly `Heap(ExecutionWord)` as the resident value, and deletes all procedural seams. Slice 5c may later select and open an attached schema. |
| Raw suspension completion | `TrapFuture` returns resident terms, mailbox resume accepts raw results, and opaque futures can hide ownership from roots. | `dreamvm-error`, `dreamvm-process`, and `dreamvm-resources` | V1a installs one consuming resume-recipe completion shape, permits owned values only inside that recipe, converts central and generated producers, proves zero-root awaits and exact slab or builder scans, then deletes old constructors. |
| `LegacyOwningTermAbi` | Makes every generated native entry declare dependence on owning `Term`. | Interpreter and native backends | Slice 5b deletes every production admission and invocation route, leaving only stale-tag rejection. After C1, completed C3 with production `RunLease`, and minimum C5, ADR 0050 may open the narrow new default-off product through the VM-local service. |
| Retired `unsafe-arena` | Moves cons only and retains stable boxes, ledger, bit-48 ownership, fixed slabs, and ambient allocation. | `dreamvm-term` and `dreamvm-gc` | V3 supplies a fresh flat-region implementation and ADR 0009 evidence, then deletes every old mechanism. |
| Static statepoint schema | Proves data shape and verification without runtime storage or binding authority. | `dreamvm-native-statepoint` | Native vertical binds it to runtime admission, roots, spills, exits, and exact `CodeBinding` leases. |
| JIT material store, raw-address registry, and retired graveyard | Keep owning terms and native addresses alive indirectly. | `dreamvm-jit-cranelift` and code-lifetime owner | Slice 5b removes their production admission. The later ADR 0050 switch uses service-owned text and bindings, code-server-owned generation and literals, and activation-owned leases, then deletes residual backstops for the admitted narrow route. |

## C1 RegionSet review slices

1. `Contracts and layout proof` changes only contracts, reproducible layout
   assertions, and compact arithmetic. It mints no attachment capability.
2. `Fragment backing and root identity` introduces
   `FragmentBackingV1`, retained exact-start metadata on
   `SealedFragmentSegment`, and opaque `RootId` values inside one move-only
   `RootGroup`. A group cannot cross backing or split retirement. It mints no
   attachment capability.
3. `VM domain and publication ownership` adds `Environment` term-domain state
   and scheduler term leases. Its proof-only publication guard was 5c
   candidate evidence, never part of the 5b descriptor law, and is deleted.
4. `Term-only guarded append-only attachment, projection, and read scan` was
   completed as proof-only 5c evidence and is now deleted; repository history
   retains it. One private move-only owner joined its publication marker, two
   stable prototype direct spaces, and a lazy cold directory, and its guarded
   transaction and receipt selected no 5b attachment occupancy, receipt, or
   production guard. It never carried process-heap embedding, a mailbox or
   public constructor, a typed full scan, retirement, reuse, or a sharing
   policy. Physical `ProcessHeap` replacement stays in 5b with no sidecar.
5. `Production scan and reuse convergence` has three review steps. Both Slice
   5a packets are complete: the representation-neutral category seal and its
   exclusive owner-bound `ExecutionWord` adapter. Slice 5b performs the atomic
   complete-holder and B5 heap replacement and installs only
   `Heap(ExecutionWord)` in the resident mailbox. It carries no dormant
   attached arm. Historical mailbox layout trials select no current attachment
   schema. ADR 0049
   adjudicates the historical storage comparison and selects B5 as the sole
   production representation. Its rejected implementation and tournament
   scaffolding are deleted; repository history retains the comparison. Slice
   5b supplies the complete major or explicit full trace needed for descriptor
   retirement and reuse. If 5c
   selects attachment, it extends that trace with typed quiescence,
   receiver-exit cleanup, attachment retirement and reuse, current-main layout,
   and density evidence before opening public and inbox zero-copy attachment.
   Holder correctness is already complete in 5b.

## Atomic Slice 5b implementation boundary

Slice 5b is the smallest atomic holder conversion because any BEAM term can
occupy any process execution or durable subsystem slot. The coherent migration
train must convert:

1. `ProcessHeap`, `Rootset`, and the `RootInventory` adapter to the versioned
   word and owner contracts, using the V1a exclusive-access compatibility mint
   rather than waiting for C3's resident and `RunLease`. This slice replaces
   young and old vectors, `HeapRegions`, the zero-sized witness, and parallel
   manifest storage with one `RegionSetOwner`; it does not add a sidecar.
2. `ProcessImpl` X and Y banks, Y frames, exception and stacktrace state,
   dictionary, pending apply and BIF state, deferred builders, pending writes,
   I/O options, and resident inbox roots.
3. Every interpreter and non-native runtime constructor, projector,
   comparator, hasher, formatter, matcher, ETF path, and copier needed by
   arbitrary nested lists and tuples.
4. Owner descriptors and scanners for every deferred family, using only the
   separate `ResidentChildren` and `ImmutableChildren::{Fragment, Literal}`
   forms. Fragment term fields use `FragmentStorageWord`. HAMT uses the
   detached-only persistent root store with independently retireable key and
   value backings. Binary, resource, magic, identity, literal, and typed
   deferred-family leases remain exact; no manifest carrier may hide an owning
   term.
5. The complete `fragment-v1` build, seal, unique and explicit shared
   ownership, transfer, heap-copy installation, cancellation, exactly-once
   manifest release, and retirement path for all durable holders. No runtime
   or public 5b path mints or uses `AttachedFragment`. The versioned state machine and
   manifest tests already freeze final `SharedImmutable` owner release for the
   tuple-and-cons precursor. Extend that terminal to the remaining admitted
   families and durable holders before C2 tunes policy.
6. Exact literal, public `OwnedTerm`, scoped public-call, process-message,
   thread, scheduler, VM, spawn, distribution, ETF, timer, scheduler-I/O, ETS,
   persistent-term, port, socket, native-inbox, resource, configuration,
   tracing, registry, host-reply, operand, metadata, debugger, loader, and
   code-server conversion for every valid graph, with no raw or old-owner
   conversion.
7. Exhaustive `DetachedTerm` conversion for signal, staging,
   cross-scheduler, token, reply-cell, and parked multi-call reply and down
   records; exact owned fiber eval completion; plus the heap-only
   `Heap(ExecutionWord)` resident mailbox value and one ordered producer queue.
   Slice 5b carries no `AttachedFragment` arm, tag, constructor, or size cost.
8. `TrapCompletion`, `OwnedException`, `ResumeRecipe`, and
   `MailboxResumeRecipe`, with compile rejection of scoped resident access,
   repository proof that no completion accepts or projects an inert word, one
   process-owned move-only mailbox recipe, zero mutable process-word roots,
   exactly-once terminal and builder rollback, exact occupied yielding-slab
   scans, and exact deferred-builder scans.
9. `RootCategory::NativeStatepoint` in its versioned `Zero` form, with
   `Dynamic(ExecutionWord slots)` rejected until the post-term native slice.
10. Fail-closed rejection of the old arena and every generated native entry.

If 5c selects attachment, it first extends the complete major or explicit full
trace with typed quiescence, receiver-exit cleanup, attachment retirement and
reuse, and density evidence. Only after those proofs pass may runtime and
public builders mint `AttachedFragment` and install the selected attached
mailbox form. That authority join does not complete or convert a missing 5b
holder.

The evidence boundary is defined in ADR 0041, including the required pinned-OTP
nested map, fun, signal, cross-scheduler, collection, yield, suspension,
cancellation, and ETF fixture. Slice 5b closes every `OffHeapTerm` family and
durable subsystem owner. C2 selects sharing, integration, adoption, chunking,
and placement policy only. Dynamic generated statepoints and code lifetime
remain later verticals, but they proceed without preserving an owning value in
execution or durable storage.

## Completion and maintenance rule

C0 is closed for this half of the architecture when ADR 0041, the term design,
this inventory, and the term, GC, process, error, BIF-traits, NIF, ETF, and
resources scopes state the same versioned ownership contracts. C1 begins only
after that agreement.

The inventory is complete at the core checkpoint when:

- no running or stopped holder contains an owning term value;
- every zero-root class has a typed owner or impossibility proof, including
  detached resources retained by a mailbox resume recipe;
- every detached holder owns a Fragment or explicit external resource;
- every native materialization and spill retains exact word, storage, and
  binding authority;
- every temporary bridge above has reached its deletion prerequisite; and
- no current owning `Term` or `OffHeapTerm` storage survives; historical
  descriptions retain their deletion rationale rather than granting a new
  storage authority.
