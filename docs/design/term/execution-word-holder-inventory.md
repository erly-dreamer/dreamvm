# Execution-word holder and detachment inventory

Status: Selected by the
[runtime architecture ceiling-removal plan](../../plans/runtime-architecture-ceiling-removal.md).

## Purpose

This inventory is the C0 authority for every durable place that can retain a
BEAM term, every boundary that detaches or copies a graph, and every temporary
bridge on the path to the private `ExecutionWord`. It complements
[ADR 0041](../../decisions/0041-separate-execution-words-from-term-ownership.md)
and the
[term and heap migration design](term-heap-kernel-migration.md).

The inventory records current code, not an assertion that the selected
architecture is already integrated. A row leaves this file only when its old
holder or bridge is deleted. If a holder remains but changes authority, update
the row in the same commit.

The exact current atomic Slice 5b code cut and its still-unselected physical
choices are recorded in the
[Slice 5b production cutover inventory](slice-5b-production-cutover-inventory.md).

## Scope and exhaustiveness

A holder belongs here when it can retain a term across an expression,
instruction, scheduler slot, process stop, queue operation, callback, thread
handoff, module generation, or public call. Short-lived local variables are
covered by the durable holder or boundary that supplies them.

The compile-time tripwires are:

- [`Boxed`](../../../crates/dreamvm-term/src/tagged.rs) and
  `MigrationTermFamily`, which exhaustively name physical term families;
- `RootCategory::ALL` and `RootInventory`, which classify process roots;
- the exhaustive process, task, inbox, and timer owner splits used to build a
  `RootScope`;
- the generated-native feature matrix, which rejects the legacy owning ABI
  under term migration; and
- the family and bridge tables below, which name deletion prerequisites.

Adding a term-bearing field, detached owner, owner slot, manifest kind, native
spill, code literal store, or transfer path requires an inventory update. A
zero-root classification is an executable claim about ownership, not an
exemption from this inventory.

## Current ownership law

The current [`Term`](../../../crates/dreamvm-term/src/term.rs) is an eight-byte
owning word. Its manual `Clone` and `Drop` dispatch through the tagged family.
[`OffHeapTerm`](../../../crates/dreamvm-term/src/off_heap.rs) certifies a graph
that was copied into detached storage and is safe for cross-thread ownership.
Neither type is the selected execution-storage or Fragment endpoint.

Under `execution-word-v1`, every running and stopped term slot instead holds a
private inert `Copy`, no-drop, `Send + Sync` `ExecutionWord`.
`ObjectStorageWord` has the same inert auto-trait law. Neither word grants
projection, provenance, lifetime, root, or mutation authority. One
process-owned `RegionSetOwner` lives inside `ProcessHeap` and owns its process
spaces, attachments, descriptors, roots, and manifests. Fragments and exact
literal owners own detached storage. A deferred family survives only in an
owner-level descriptor.

Current migration state stops before that physical join. Completed Slice 4
contains the private term-only owner core, its publication marker, two stable
prototype direct spaces, lazy cold directory, guarded append-only attachment,
borrowed projection, and immediate tuple-and-cons scan. It can mint only a
private move-only nonowning `AttachedUnique` after publishing one complete
sole-owner Fragment payload. Both Slice 5a packets are also complete: the
representation-neutral category seal has exact ranges and retained typed
zeros, while its owner-bound adapter shallow-validates `ExecutionWord` roots
through one weak-only scan stamp and a non-escaping higher-ranked authority.
Neither packet traces graph interiors or grants collection completion,
quiescence, retirement, or reuse. The owner is not embedded in `ProcessHeap`
and has no production or mailbox consumer. Slice 5b atomically replaces the
legacy heap authorities with this owner; no optional or parallel sidecar is
allowed.
Resident descriptors use `ResidentChildren` execution-word slots. Immutable
descriptors use `ImmutableChildren::Fragment` or
`ImmutableChildren::Literal`; Fragment ranges contain
`FragmentStorageWord`, never `ExecutionWord`. Each immutable range is
co-located in the descriptor's exact recorded owner; a descriptor cannot pair
the range with another owner or recover it globally. No descriptor payload may
contain `Term`, `OffHeapTerm`, `Any`, or a direct process pointer. HAMT maps use
a detached-only `PersistentMapStore` whose keys and values retain portable
immediates or independently retireable sealed Fragment roots. Default
iteration uses a bounded cursor; caller-owned ordered materialization retains
only roots or positions. A persistent key and independently replaceable value
cannot share one backing or manifest-retirement unit. Multi-root storage is
limited to one semantic lifetime unit unless a later partitioned authority
permits independent retirement.

The RegionSet storage owner is `Send + !Sync`. Projection and mutation require
`!Send + !Sync` `TermScope`, `TermRef`, RegionSet execution or collection
authority, and later `RunLease` values. C3 may move a resident only after a
consuming quiescence transition publishes all roots and continuations and
removes or pins thread-affine attachments. This inventory records that
dependency and does not claim C3 integration.

`RegionSetOwner` replaces the current `ProcessHeap` young and old vectors and
old `HeapRegions` authority in C1 slice 5b. It is never an additive sidecar, a
`ProcessRareState` member, or storage recovered through a scheduler or PID
table. Fixed process spaces are hot. Attachments and descriptors use lazy paged
cold storage. Owner generation, scope epoch, and per-slot attachment generation
are distinct nonzero, nonwrapping authorities.

`TermPublicationGuard` revalidates the owner generation and scope epoch. While
the destination slot is closed, it selects a fresh nonzero attachment
generation, or advances it for reuse, and atomically publishes that generation,
owner kind, bounds, backing, manifest, and move-only `RootGroup`. Only after the
complete slot is visible may it mint an attached handle.

`TermDomainState` coordinates generations, guard accounting with sticky exact
or inconclusive precision, and terminal state. Impossible telemetry and
control-lock poison both make precision inconclusive. Guard release cannot
unwind after slot publication. It never owns, discovers, or projects process
RegionSets. Teardown
nonblockingly seals new publication admission. After the 5b embedding, every
guard still borrows its scheduler lease, so each scheduler drops its guards,
`ProcessHeap` values, embedded `RegionSetOwner` values, and local term stores
before releasing that lease. The final lease terminalizes the term domain
exactly once; the identity owner terminalizes only afterward.

Public and transport boundaries use distinct exact owners. `OwnedTerm` is a
portable immediate or shared sealed Fragment root. `DetachedTerm` is a
move-only portable immediate or unique sealed Fragment root. Neither is an
execution holder or an `OffHeapTerm` wrapper.

## Running and stopped execution holders

| Current holder | Current ownership and root law | Selected authority | Deletion or conversion prerequisite |
| --- | --- | --- | --- |
| `dreamvm_term::Term` | The word owns its tagged payload; clone and drop perform family work. Raw words are `!Send + !Sync`. | Private `ExecutionWord`; ownership moves to `RegionSetOwner`, Fragment, literal, or manifest. | Every execution holder uses the word; each family has a flat form or owner descriptor; the old owning clone and drop paths are deleted. |
| `dreamvm_gc::ProcessHeap::{young, old, regions}` | The safe backend retains `Vec<Term>` snapshots. The arena backend separately owns `HeapRegions`, stable boxed owners, and a ledger. | Exactly one `RegionSetOwner` embedded in `ProcessHeap`, with fixed process spaces and lazy paged cold attachments and descriptors. | C1 slice 5b atomically replaces both vectors, `HeapRegions`, the zero-sized witness, and parallel manifest storage. It never adds a sidecar. Slice 5c supplies complete trace, typed quiescence, receiver-exit cleanup, retirement and reuse, and density evidence before public attachment opens. |
| `dreamvm_gc::Rootset` | Retains completeness-marked mutable `Term` slots for collector rewriting. The scheduler's sealed path reuses one `Vec<Option<&mut Term>>` allocation after rejecting holes. | `root-inventory-adapter-v1` yields mutable `ExecutionWord` slots. | V1a converts every provider and collector entry together; no independently assembled owning root set remains. |
| `dreamvm_sched::root_inventory::{RootScope, RootInventory, LegacyRootsetAdapter}` | `RootInventory` is the production classification authority. Its representation-neutral seal now verifies exact category-major ranges and retained typed zeros; `LegacyRootsetAdapter` only converts that seal to the current Term-based `Rootset`. | `RootInventory` remains authoritative and gains the versioned execution-word adapter under an abstract exclusive execution/collection authority. | V1a deletes `LegacyRootsetAdapter` after running, hibernate, taskless, and native-zero count and poison proofs pass. C3 later makes `RunLease` the sole authority mint without changing the adapter. |
| `dreamvm_interp::ProcessImpl` X registers and Y stack | `x_regs` and `y_stack` retain owning `Term` values. | Process-resident `ExecutionWord` banks under `RegionSetOwner` and the exclusive execution authority. | V1a converts both banks, their live extents, hibernate shapes, and every opcode accessor using the compatibility authority; C3 later replaces only that mint with `RunLease`. |
| `ProcessImpl` dictionary, exception, pending apply, yielding BIF, caught stacktrace, and pending exception | These fields retain `Term`, `Exception`, or continuations whose own fields contain terms. The interpreter's `gc_root_authorities` split enumerates them. | `ExecutionWord` fields named by `RootInventory`; owner-only state remains behind typed authorities. | V1a converts the complete arbitrary-term state and proves every lifecycle variant. |
| `dreamvm_error::Exception` and `OffHeapException` | `Exception` owns reason, arguments, trace, and error-info terms. `OffHeapException` duplicates the shape with `OffHeapTerm` for dirty transfer. | Process exceptions use `ExecutionWord`; `OwnedException` uses `OwnedTerm` for every escaped term field. | V1a converts resident exceptions and central dirty or trap transfer together, then deletes `OffHeapException` from those paths. |
| `dreamvm_error` yielding BIF continuations | Continuation implementations retain `Term` fields and vectors and expose mutable roots. | Process-owned, non-`Send` continuation fields use exact `ExecutionWord` slots; async completion is a separate owned graph or resume recipe. | V1a migrates every term field, exact immutable count, and complete mutable root visitor. It does not fragment or reject yielding continuations. |
| `dreamvm_process::ProcessRareState` | Retains I/O option terms, pending dictionary writes, deferred builders, detached reply cells, fiber park state, and mailbox await state. | Resident values and deferred builders use exact `ExecutionWord` roots; signal reply cells use `DetachedTerm`; a parked mailbox await owns one move-only recipe with zero process-word roots; fiber reply and eval completions use the exact detached or owned forms below. It never stores `RegionSetOwner`. | V1a converts resident roots, reply cells, fiber fields, and suspension protocols together, including install failure, cancellation, and receiver-exit terminals. RegionSet authority remains in `ProcessHeap`. |
| `dreamvm_process::InboxEntry` | Resident messages and sequence-trace labels may own `Term`; staged entries own `OffHeapTerm`. `Inbox::visit_roots_mut` exposes resident heap-bearing slots. | Every resident value is `Heap(ExecutionWord)` or `AttachedFragment(AttachedFragmentRoot)`; staged values use `DetachedTerm`. | Slice 5b converts every resident and staged arm, preserves one ordered producer queue, deletes the ownership Boolean and procedural detachment, and constructs only the heap arm. Slice 5c opens the attached arm after complete trace, quiescence, receiver-exit, retirement, reuse, and density proofs. |
| `dreamvm_process::{Signal, StagedSignal, StagedEntry, StagedToken}` | Reasons, request ids, labels, and messages use `Term` or `OffHeapTerm`; enqueue relies on `detach_payloads`. | Every term-bearing field uses move-only `DetachedTerm`; pid, port, reference, and atom identity fields stay typed identities. | V1a converts every arm exhaustively and deletes `detach_payloads`, raw constructors, and any second Fragment queue. |
| `dreamvm_process::TrapFuture` | An opaque `Send` future returns `Result<Term, Exception>` and may capture graph ownership that the root inventory cannot inspect. | A `Send` future returns `TrapCompletion::Owned(Result<OwnedTerm, OwnedException>)` or `TrapCompletion::Resume(Box<dyn ResumeRecipe + Send>)`. | V1a converts the central trap and generated dirty paths, then manual producers; old raw constructors fail compile and disappear without disabling traps. |
| `dreamvm_error::MailboxAwait` and mailbox resume state | The parked state is identity and scan-bearing, while wake resumes through a raw-term native continuation path; no exact recipe owner or terminal rollback law is frozen. | The process await state owns one move-only `MailboxResumeRecipe`. It contains no word or borrow, may own typed plain data and exact detached resources, and contributes zero mutable process-word roots. Match, timeout, or interruption consumes it under `ResumeContext`; cancellation or exit drops it; install or builder failure rolls back and releases once. | V1a deletes raw mailbox-result constructors and proves match, timeout, interruption, cancellation, process exit, await-install failure, builder rollback, cleanup, and exactly-once resource retirement without disabling awaits. |
| `dreamvm_error::DeferredMessageBuilder` | A non-`Send` process continuation retains `Term` fields and reports mutable roots. | Term fields are resident `ExecutionWord` slots with an exact immutable count and complete mutable scan. | V1a converts the builder in place and rejects opaque, detached, or uncounted term-bearing fields. |
| `dreamvm_process::FiberPark::MultiCall::{replies, server_down}` | Multi-slot gather state stores accumulated bare replies and monitor-down reasons as `OffHeapTerm`. | The parked process state owns move-only `DetachedTerm` carriers. Re-parking moves them; completion consumes through the resume builder; interruption, cancellation, exit, replacement, or drop retires unconsumed carriers once. | V1a converts both vectors, proves every normal, timeout, interruption, cancellation, exit, replacement, and failed-install terminal, and rejects cloning or an `OffHeapTerm` fallback. |
| `dreamvm_process::FiberDeliver::{EvalReturn, EvalRaised}` | One-slot eval completion stores a result, reason, and stacktrace as `OffHeapTerm`. | Eval return owns `OwnedTerm`; eval raise owns typed class plus `OwnedTerm` reason and stacktrace. The next poll consumes them; cancellation, exit, replacement, failed installation, or drop releases them once. | V1a converts all three term fields and proves return, raise, cancellation, process exit, replacement, failed resume installation, and exactly-once drop. |
| `dreamvm_process::SpawnIntent` | MFA arguments and failure payloads use detached `OffHeapTerm` values. | Spawn intent owns one or more exact Fragments and explicit identity capabilities. | C2 converts every arm and proves spawn rejection, target death, and cross-VM classification. |
| `dreamvm_sched::Task` and scheduler process storage | `Task` owns `ProcessImpl`; pool and process-kernel splits classify task, detached, and native roots. | One resident owns word banks and the `ProcessHeap`-resident `RegionSetOwner` under a non-cloneable `RunLease`. Scheduler storage never owns a RegionSet side table. | V1a converts term slots under a temporary authority minted from the existing exclusive mutable task/process boundary. C3 installs the resident and makes `RunLease` the sole mint without changing the word or root schema. |
| `dreamvm_interp::{LeafJitOutcome, UnwoundFrame}` | JIT results and unwound Y frames contain owning `Term` values. | Typed native exits and process-owned spills use `ExecutionWord` under exact statepoint and binding leases. | Generated execution remains rejected through V1a; the native vertical converts these holders before admission resumes. |
| `NativeRecursionYieldState` and `NativeRecursionContinuation` | Current fields are numeric cursors and code metadata, so `RootInventory` classifies them as zero term roots. | Retain zero-root status only while the structs cannot capture an execution value. | Any term-bearing field requires a statepoint-root row and inventory update before landing. |

## Root categories

`RootCategory::ALL` currently names these process-root classes:

| Mutable term categories | Current zero-authority categories |
| --- | --- |
| X register, Y stack, dictionary key and value, caught stacktrace, exception, pending exception class and value, pending apply, yielding BIF, active sequence-trace label, inbox message and label, deferred message, pending dictionary key and value, and I/O option | Opaque trap capture, opaque mailbox-await capture, detached process boundary, outbound distribution, timer payload, public call, attached Fragment, native statepoint, scheduler task boundary, native-fiber resume, and opaque native execution owner |

V1a converts every mutable category to `ExecutionWord`. Zero categories must
retain an owner-minted proof that they are detached, attached, identity-only,
or impossible in the selected lifecycle. Version 1 freezes
`RootCategory::NativeStatepoint` as
`Zero(NativeStatepointRootAuthority) | Dynamic(ExecutionWord slots)`. V1a can
mint only `Zero`; `Dynamic` remains unavailable until the post-term native
slice supplies descriptor-selected slots under the production `RunLease`.
V1a closes `OpaqueTrapCapture` with a producer-minted proof that the future
contains only owned completion or a `Send` resume recipe. It closes
`OpaqueMailboxAwait` with typed identity, deadline, cleanup, scan state, and one
process-owned move-only `MailboxResumeRecipe`. The recipe may own exact detached
resources even though the class has zero mutable process-word roots. Neither
proof permits a hidden execution word or borrow. Opaque native execution owners
remain blockers until the native statepoint vertical supplies an exact owned
or statepoint boundary.

## Term-family interiors

| Family or interior | Current owner | Version 1 disposition | Deletion prerequisite |
| --- | --- | --- | --- |
| `ConsCell { head, tail }` | Per-cell box, slab owner, process arena, or detached atomic cell depending on allocation mode | Two adjacent `ExecutionWord` fields in a process block, or two adjacent `FragmentStorageWord` fields in a Fragment segment | V1a covers all list operations and removes legacy cons admission; V3 deletes slab and address-bit ownership. |
| `Boxed::Tuple` | Stable boxed owner containing a term vector | One object header plus flat `ExecutionWord` fields in process storage, or `FragmentStorageWord` fields in a Fragment segment | V1a covers all tuple operations and deletes the tuple owner descriptor and ledger seams. |
| `SortedMap(Vec<(Term, Term)>)` | Stable boxed map plus recursively owned keys and values | `DeferredFlatMapDescriptor` with count and order metadata plus `ResidentChildren` in `key0, value0, ...` order or exact `ImmutableChildren::{Fragment, Literal}` ranges, followed later by flat-map header and process `ExecutionWord` or Fragment `FragmentStorageWord` fields | V1a deletes owning child payloads and proves exact scan order; the later family migration deletes the descriptor after comparison, hash, ETF, mutation, and forced-GC proof. |
| `HamtMapStorage`, canonical key schedules, and current iteration snapshots | Shared `Arc` persistent storage with `Term` keys, values, and cached term vectors | Detached-only `HamtDescriptor` owning `Arc<PersistentMapStore>`; entries use inline portable immediates or independently retireable sealed Fragment roots, default iteration uses a bounded cursor, and caller-owned ordered materialization retains roots or positions | V1a deletes all shared `Term` storage and current iteration snapshots, proves independent old-value retirement under retained keys, and proves nested maps, canonical semantics, structural sharing, attached reads, same-domain reuse, and cross-VM recanonicalization without whole-map rebuild. |
| `FunClosure::env` | Stable boxed fun with `Vec<Term>` environment | `DeferredFunDescriptor` with metadata and typed identity and code leases plus `ResidentChildren` in environment order or exact `ImmutableChildren::{Fragment, Literal}` ranges | V1a deletes owning child payloads and proves exact scan order; the later family migration deletes the descriptor after local-fun provenance, reload, ETF, and call proofs pass. |
| `NativeRecord::fields` | Stable boxed record with term fields | `DeferredNativeRecordDescriptor` with metadata and field names plus `ResidentChildren` in definition order or exact `ImmutableChildren::{Fragment, Literal}` ranges | V1a deletes owning child payloads and proves exact scan order; the later family migration deletes the descriptor after comparison, hash, ETF, atom-order, reload, and forced-GC proofs pass. |
| Big integer and float | Stable owning box | Header plus inline scalar or digit words | Arithmetic, comparison, formatting, ETF, allocation, and forced-GC evidence delete their descriptors. |
| Pid, port, ref, and magic-ref shell | Stable box retaining canonical identity or `VmIdentityDomain`; magic values retain a payload | Fixed header words plus exact identity and magic leases where needed | ADR 0040 semantics, terminal domains, hashing, routing, ETF, and two-VM proofs pass. |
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

| Current holder | Current boundary and owner | Selected authority | Deletion prerequisite |
| --- | --- | --- | --- |
| `dreamvm_term::OffHeapTerm` | Deep-copies heap-backed structure into a detached per-node graph and certifies `Send + Sync`. | `OwnedTerm` for public shared ownership, `DetachedTerm` for unique signal transport, or an exact C2 subsystem Fragment owner. | V1a removes it from descriptors, public calls, migrated list and tuple paths, all signal and cross-scheduler records, and suspension completion. C2 converts the remaining rows, then deletes the type and ambient atomic allocation. |
| `dreamvm_ir::{Operand::Literal, Instruction::SelectVal, DreamModule, ModuleMetadata, RecordFieldDef}` | Lowering detaches literals and metadata into `OffHeapTerm`; an `Arc<DreamModule>` owns one code generation. | Exact literal Fragment or immutable literal owner retained by `CodeBinding`. | V1a converts exact literals containing migrated lists or tuples through the minimum Fragment path. Remaining family materialization and current/old generation, reload, purge, and stale-ticket proofs finish in C2 and the code-lifetime vertical. |
| `dreamvm_code_server::{PendingModule, ModuleEntry, CodeServer}` | Current, old, and pending generations retain `Arc<DreamModule>` and therefore detached literals. | Exact VM-generation `CodeBinding` owns literal and text leases; live frames retain that binding. | Code-lifetime vertical covers on-load staging, publication, reload, soft and hard purge, and shutdown. |
| `dreamvm_ets::Stored`, hash shards, `OrderedKey`, and AVL nodes | Tables retain detached keys and objects in `OffHeapTerm`; lookup copies into the caller's arena. | Table-owned Fragments or an ETS-specific exact store using the same Fragment and manifest contracts. | C2 proves copy-on-insert/read, set and bag equality, ordered-set numeric ordering, fixation, traversal, and table teardown. |
| ETS compiled match-spec source, IR literals, TLS bindings, and cache | Source/cache owners are detached, while compiled patterns, expressions, and binding slots retain ordinary `Term`. | Exact table or compiled-program owner with Fragment-backed literals; invocation bindings are process `ExecutionWord` roots. | Compile, cache eviction, magic-ref recovery, execution, exception, and cross-VM proofs cover every literal and binding slot. |
| `PersistentTermTable` maps and snapshots | Keys and values are `OffHeapTerm`; get copies into the caller arena. | VM-local persistent Fragment or exact immutable store. | C2 proves put, put_new exact equality, get/all copy behavior, replacement, erase, memory accounting, and teardown. |
| `dreamvm_timer::LiveTimer` | Destination and message are detached `OffHeapTerm`; `TimerRootAuthority` claims zero mutable roots. | Timer owns exact Fragment payloads and identity capabilities. | C2 proves cancel/fire races, exactly-once delivery or retirement, scheduler movement, and VM teardown. |
| `dreamvm_resources::Resource` and native resource allocations | `Arc` or exact native generation/type leases own external state. Resource state can retain detached values. | Manifest resource leases remain external to word storage. | Resource descriptors and manifest entries prove close, finalizer, panic, generation reload, and destructor-once behavior. |
| `CrossSchedSignal` and reply cells | Cross-scheduler queues retain `OffHeapTerm` messages, reasons, ids, results, and dictionary-key requests. | Every term-bearing field uses move-only `DetachedTerm`; identity fields and reply capabilities remain typed. | Slice 5b converts every variant and proves FIFO, priority, cancellation, owner death, migration flush, unique retirement, and receiver heap-copy installation. Slice 5c adds receiver attachment and exit cleanup. |
| Parked fiber multi-call and eval delivery | `FiberPark::MultiCall` retains detached replies and server-down reasons; `FiberDeliver` retains eval result, reason, and stacktrace through `OffHeapTerm`. | V1a uses `DetachedTerm` for the multi-call accumulator and exact `OwnedTerm` completion fields for eval delivery, with one consuming or drop terminal per owner. | Convert with the process signal and suspension boundary, exercise every terminal, then delete all fiber-side `OffHeapTerm` fields before V1a completes. |
| `DistEvent` and distribution inboxes | VM-local queues retain detached message, trace, exit, monitor, and request values. | Distribution ingress owns source-classified Fragments until attachment or retirement. | C2 plus ADR 0040 prove wire provenance, peer binding, node down, queue drain, and two-VM isolation. |
| `NativeMessageInbox` | Pid and registered-name messages retain `OffHeapTerm`. | Per-VM inbox entries own Fragments. | C2 converts production and fallback paths and proves registered-name resolution, target death, and VM teardown. |
| `SocketDeliveryRegistry`, pending deliveries, and `SocketMessage` | Registrations retain socket terms; framed payloads and scheduler-side builders mix detached and resident terms. | Registry owns bytes/resources; scheduler conversion builds a Fragment or resident result under an explicit call scope. | C2 covers active/passive transitions, deferred HTTP builders, cancellation, close/error ordering, and registry teardown. |
| Native trap resume and result records | Scheduler-side trap send state and results retain `Term` or `Exception`. | `TrapCompletion` owns `OwnedTerm` or `OwnedException`, or a `Send` recipe builds through `ResumeContext`; resident words appear only after validated re-entry and installation. | V1a converts central native-trap and generated dirty producers, then manual producers, and proves cancellation, stale re-entry, exactly-once retirement, and no resident capture. |
| Public `OwnedTerm` and the Rustler-shaped call arena | `OwnedTerm` currently wraps detached ownership; the call arena retains owning `Term` roots behind branded handles. | `OwnedTerm` is exactly a portable immediate or shared sealed Fragment root; `TermScope`, `TermRef`, `BifArgs`, and `TermBuilder` provide the branded call facade. | V1a deletes raw and old-owner conversions and ambient construction, then proves borrow, copy, explicit share, allocation, nested return, panic, cross-VM rebuild, and thaw-time collection. |
| VM settings containing term values | Cold configuration may retain `OffHeapTerm`, such as error logger format depth. | VM-local owned Fragment or a typed scalar configuration. | C2 converts each term-bearing setting and VM teardown path. |

## Detachment and transfer frontiers

| Frontier | Current operation | Required replacement contract |
| --- | --- | --- |
| Process-to-process send | Detach or destination-copy the sender graph, then stage or install it in the receiver inbox. | Build one self-contained Fragment and preserve sender observation and selective-receive ordering. Slice 5b copies into the receiver heap before resident publication. Slice 5c may attach before publication after its authority proofs pass. |
| Signal enqueue | Mutate `Signal<Term>` in place through `detach_payloads`. | V1a constructs the exhaustive typed signal with move-only `DetachedTerm` before queue admission; identity-only fields remain typed identities. |
| Cross-scheduler signal handoff | Put `OffHeapTerm` into `CrossSchedSignal` and reply cells. | V1a moves `DetachedTerm` with the record through the one ordered producer queue; a raw execution word never crosses alone. |
| Other cross-thread subsystem handoff | Put `OffHeapTerm` into native, timer, socket, distribution, ETS, persistent-term, or resource-retained storage. | C2 moves exact Fragment authority with the owner record and proves each subsystem lifecycle. |
| Trap, async, dirty, and fiber suspension | Capture or return `Term` through opaque futures and continuation objects; fiber park and delivery fields retain `OffHeapTerm`. | V1a returns an owned result graph or typed `Send + 'static` data and exact detached resources in a consuming resume recipe; converts the named fiber fields to detached or owned completion; and keeps resident yielding state as exact process roots. |
| Mailbox await resume | Resume a parked native path with a raw mailbox term or state-returning shortcut. | V1a makes the process await state own one move-only recipe with zero process-word roots. Match, timeout, or interruption consumes it through `TermBuilder`; cancellation or exit drops it; await-install or builder failure rolls back and releases every resource once. |
| Spawn | Retain detached arguments or failure terms in `SpawnIntent`. | Spawn record owns exact Fragments and transfers or retires them once. |
| ETS insert and read | Detach into the table; copy out to the caller arena. | Table acquires a self-contained Fragment or exact store entry; read explicitly builds in caller storage. |
| Persistent term put and get | Detach on put; copy on get. | Persistent owner acquires/replaces an immutable Fragment; get builds in caller storage. |
| Timer start, cancel, and fire | Timer retains detached destination and message. | Timer owns one Fragment capability through exactly one fire, cancel, or teardown result. |
| Module lowering and code publication | Detach literals into `DreamModule`; JIT copies Terms into materialization stores. | Exact literal owner and generation lease enter one `CodeBinding`; native code retains the binding, not a raw address. |
| Public owned conversion | Detach a raw `Term` into `OwnedTerm`. | Copy from scoped `TermRef`, seal a call or detached Fragment, and expose only a portable immediate or shared sealed Fragment root. |
| Cross-VM movement | `transfer_term_to_vm` rebuilds identities and graph storage, with an `OffHeapTerm` wrapper for detached input and output. | Destination factory externalizes known-source Internal identities, reacquires leases, builds a destination Fragment, and never reinterprets a source owner slot. |

Slice 5b implements `fragment-v1` build, seal, unique movement, heap-copy
installation, and pre-publication consuming retirement for every migrated list
or tuple that reaches a literal, public-owned, message, scheduler, thread, or
VM frontier in this table. It cannot send that migrated graph through
`OffHeapTerm`, and it cannot mint or use `AttachedFragment`. A frontier not yet
capable of that conversion rejects before an `ExecutionWord` escapes. Slice 5c
adds attachment retention and attached retirement after the complete trace,
quiescence, receiver-exit, reuse, and density proofs, and completes V1a. V1a
additionally closes the entire signal, cross-scheduler signal,
trap/native-completion, fiber reply and eval-completion, and mailbox-resume rows
for arbitrary term families through typed descriptors and Fragments. C2 reuses
that carrier for the remaining timer, distribution, ETS, persistent-term,
native-inbox, socket, resource, configuration, and other durable subsystem rows
and selects sharing, integration, adoption, and placement policy.

## Native and code-material holders

| Current holder | Current law | Selected law and deletion gate |
| --- | --- | --- |
| `dreamvm_jit_cranelift::JitFrame` | Raw `*mut Term` X/Y banks and exception pointer form the private ABI. | Uses `ExecutionWord` banks only after the exact statepoint and private ABI versions agree; V1a rejects entry. |
| `JitScratch` and unwind storage | TLS scratch owns `Vec<Term>` and `Vec<UnwoundFrame>`; deopt clones owning values. | Process-owned compact spill and typed exit records contain `ExecutionWord`; no clone/drop movement remains. |
| `MaterializationStore` | Owns boxed `Term` literals and case tables and publishes projected raw addresses. | Exact literal generation in `CodeBinding`; raw material pointers are never lifetime authority. |
| `CodeBindingGroup`, compiled functions, `JitCache`, and retired graveyard | Per-scheduler compiler state owns text and some binding material; raw-address registry and graveyard extend lifetime. | VM-local scheduler-shared text plus exact generation binding leases; delete per-scheduler duplication, raw-address lookup, and graveyard after reload/purge proofs. |
| `dreamvm_native_statepoint` schema | Version 1 statically describes term words and canonical locations but is not runtime-bound. | Runtime admission certificate names the same execution-word, root-adapter, private ABI, and code-binding versions and is independently verified. |

No generated path is admitted because it does not itself construct a migrated
family. Arbitrary arguments, literals, helper results, exceptions, returns,
spills, and side exits can carry any family.

## Temporary bridges and deletion owners

| Bridge | Current value | Owner | Delete or replace when |
| --- | --- | --- | --- |
| Private `ExecutionWord`, safe proof backend, and term-only owner core | Freezes the selected bit encoding, strict-provenance projection, stale-ticket rejection, complete-scan reuse premise, inert-word `Send + Sync`, safe-owner `Send + !Sync`, and thread-bound projection and mutation authority without a production mint. Slice 4 joins the marker, two prototype direct spaces, lazy cold directory, guarded sole-owner Fragment attachment, nonowning capability, borrowed projection, and immediate scan in one private move-only owner. Both 5a packets are complete: the category seal supplies exact ranges and retained typed zeros, and the owner-bound adapter supplies weak scan identity plus shallow exact-owner word admission while keeping `Term` holders. | `dreamvm-term`, `dreamvm-gc`, and `dreamvm-sched` | Bind the completed adapter, words, and owner through the atomic 5b `ProcessHeap` replacement, convert every holder, and keep every proof-only constructor unreachable from production. |
| `legacy_family_bridge` | Exhaustively classifies families and their trace or manifest obligations. | `dreamvm-term` | Retain the classifier, but replace owning per-object payloads with the closed descriptor child forms and persistent-root HAMT store before V1a. Delete each family arm after its migration. |
| `LegacyProcessTerm` and `LegacyDetachedTerm` | Move-only wrappers around current `Term` and `OffHeapTerm`. | `dreamvm-gc` | Replace, rather than embed, them with closed RegionSet or immutable-range descriptors and typed manifest leases before a production word constructor. |
| Zero-sized migration witness in `ProcessHeap` | Proves feature composition without changing layout or production storage. | `dreamvm-gc` | C1 slice 5b replaces it, the young and old vectors, and `HeapRegions` with one real `RegionSetOwner`. No additive sidecar survives. |
| `LegacyRootsetAdapter` | Consumes the verified representation-neutral category seal and reuses its allocation as a `Rootset<'_>` of mutable `Term` slots. It no longer classifies or counts roots. | `dreamvm-sched` | Delete the Term-only consumer when 5a's owner-bound `ExecutionWord` adapter enters the atomic 5b holder conversion. |
| V1a exclusive-access compatibility mint | The current scheduler already has an exclusive mutable task/process collection boundary, but not C3's final resident or production `RunLease`. | `dreamvm-sched` and `dreamvm-gc` | Mint the abstract root-adapter authority only from that borrow during V1a. C3 makes `RunLease` the sole mint and deletes this bridge without changing `root-inventory-adapter-v1`. |
| `external_manifest` nucleus | Proves typed consuming lease ownership and cold conservation counters. Slice 4 privately consumes the unique Fragment precursor and publishes one manifest, backing, root group, and identity as a complete occupied RegionSet slot. No production descriptor or carrier consumes it. | `dreamvm-term` | V1a binds it to descriptors, minimum list and tuple Fragments, literals, public ownership, signals, and suspension. C2 completes remaining durable owners and policy. |
| `OffHeapTerm` | Certifies a detached graph using the current per-node owner representation. | `dreamvm-term`, with boundary owners in each subsystem | V1a deletes it from descriptors, public ownership, lists and tuples, signals, cross-scheduler signal records, and suspension. C2 converts every remaining named holder, then deletes the type and atomic allocation mode. |
| Raw public and native conversions | `from_raw`, `into_raw`, `from_off_heap`, `into_off_heap`, owning argument slices, and ambient arena construction bridge current callbacks. | `dreamvm-term`, `dreamvm-nif`, `dreamvm-bif-traits`, and `dreamvm-etf` | V1a installs `TermScope`, `TermRef`, `BifArgs`, `NativeCall`, and `TermBuilder`, then deletes every raw or old-owner escape. |
| Procedural signal detachment | `Signal::detach_payloads`, mixed `Term` and `OffHeapTerm` staging records, an ownership Boolean, and manual reply-cell conversion encode ownership by convention. | `dreamvm-process` and `dreamvm-resources` | Slice 5b converts every term-bearing arm to `DetachedTerm`, converts resident storage to the closed heap or attachment schema, constructs only the heap arm, and deletes all procedural seams. Slice 5c opens the attached arm. |
| Raw suspension completion | `TrapFuture` returns resident terms, mailbox resume accepts raw results, and opaque futures can hide ownership from roots. | `dreamvm-error`, `dreamvm-process`, and `dreamvm-resources` | V1a installs owned completion and consuming resume recipes, converts central and generated producers, proves zero-root awaits and exact resident continuation scans, then deletes old constructors. |
| `LegacyOwningTermAbi` | Makes every generated native entry declare dependence on owning `Term`. | Interpreter and native backends | Native statepoint vertical adopts the versioned word and binding contract; old ABI then disappears. |
| Current `unsafe-arena` | Moves cons only and retains stable boxes, ledger, bit-48 ownership, fixed slabs, and ambient allocation. | `dreamvm-term` and `dreamvm-gc` | V3 supplies a fresh flat-region implementation and ADR 0009 evidence, then deletes every old mechanism. |
| Static statepoint schema | Proves data shape and verification without runtime storage or binding authority. | `dreamvm-native-statepoint` | Native vertical binds it to runtime admission, roots, spills, exits, and exact `CodeBinding` leases. |
| JIT material store, raw-address registry, and retired graveyard | Keep owning terms and native addresses alive indirectly. | `dreamvm-jit-cranelift` and code-lifetime owner | Code-lifetime vertical installs independently owned text and exact literal/binding leases, then deletes all three backstops. |

## C1 RegionSet review slices

1. `Contracts and layout proof` changes only contracts, reproducible layout
   assertions, and compact arithmetic. It does not mint `AttachedUnique`.
2. `Compact backing and root identity` introduces
   `CompactTupleConsBackingV1`, retained exact-start metadata on
   `SealedFragmentSegment`, and opaque `RootId` values inside one move-only
   `RootGroup`. A group cannot cross backing or split retirement. It does not
   mint `AttachedUnique`.
3. `VM domain and publication ownership` adds `Environment` term-domain state,
   scheduler term leases, and `TermPublicationGuard`. It does not mint
   `AttachedUnique`.
4. `Term-only guarded append-only attachment, projection, and read scan` is
   complete. One private move-only owner joins its publication marker, two
   stable prototype direct spaces, and a lazy cold directory. Its guarded
   transaction prepares every fallible resource, publishes one boxed
   sole-owner Fragment payload, then commits the slot cursor and mints a
   move-only nonowning capability. Borrowed projection validates the complete
   receipt and object locus before an allocation-free immediate tuple-and-cons
   scan follows local references through the same backing. It has no
   process-heap embedding, mailbox or public constructor, typed full scan,
   retirement, reuse, or sharing policy. Physical `ProcessHeap` replacement
   stays in 5b with no sidecar.
5. `Production scan and reuse convergence` has three review steps. Both Slice
   5a packets are complete: the representation-neutral category seal and its
   exclusive owner-bound `ExecutionWord` adapter. Slice 5b performs the atomic
   holder, heap, and resident-mailbox schema replacement, but runtime and public
   installation use heap copy and cannot mint or use `AttachedFragment`. Slice
   5b's inactive
   [layout evidence](../../perf/experiments/term-resident-mailbox-layout.md)
   selects a direct 16-byte resident value and a common entry bounded at 32
   bytes, with zero indirections and placement allocations for either arm.
   Its separate
   [storage-kernel evidence](../../perf/experiments/term-region-set-storage-kernel.md)
   retains the full exact-domain higher-ranked authority with B4 as a separate
   unified-backing control and B5 as the coallocated leading hypothesis. It
   selects no production kernel. ADR 0046 authorizes one default-off,
   production-unreachable B4 and B5 evidence feature under the mandatory
   admission matrix. A later ADR must select one exact candidate before raw
   provenance and lifecycle may enter production.
   Slice 5c supplies the complete major or explicit full trace, typed quiescence,
   receiver-exit cleanup, retirement and reuse, and density evidence. Only
   then does it open public and inbox zero-copy attachment. V1a completes only
   at the end of 5c.

## Atomic V1a implementation boundary

V1a spans C1 slices 5b and 5c and completes only at the end of 5c. Slice 5b is
the smallest atomic holder and schema conversion because any BEAM term can
occupy any process execution slot. One commit under the migration feature must
convert:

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
5. The minimum `fragment-v1` build, seal, unique transfer, and heap-copy
   installation path with exactly-once pre-publication manifest release from
   `Building`, `SealedUnique`, and `InTransit`. Slice 4's `AttachedUnique`
   remains an internal focused proof; no runtime
   or public 5b path mints or uses `AttachedFragment`. The versioned state
   machine and manifest tests also freeze final `SharedImmutable` owner release
   before C2 adopts sharing at the remaining durable boundaries.
6. Exact literal, public `OwnedTerm`, scoped public-call, process-message,
   thread, scheduler, and VM conversion for every migrated list or tuple at
   each boundary reached by the vertical, with no raw or old-owner conversion.
7. Exhaustive `DetachedTerm` conversion for signal, staging,
   cross-scheduler, token, reply-cell, and parked multi-call reply and down
   records; exact owned fiber eval completion; plus the selected direct closed
   resident mailbox form, with an uninhabited `AttachedFragment` arm, and one
   ordered producer queue. Its exact nonowning attached locator is an external
   word plus a nonzero slot attachment generation; the resident scope supplies
   the owner.
8. `TrapCompletion`, `OwnedException`, `ResumeRecipe`, and
   `MailboxResumeRecipe`, with compile rejection of scoped resident access,
   repository proof that no completion accepts or projects an inert word, one
   process-owned move-only mailbox recipe, zero mutable process-word roots,
   exactly-once terminal and builder rollback, and exact resident yielding and
   builder scans.
9. `RootCategory::NativeStatepoint` in its versioned `Zero` form, with
   `Dynamic(ExecutionWord slots)` rejected until the post-term native slice.
10. Fail-closed rejection of the old arena and every generated native entry.

Slice 5c then supplies the complete major or explicit full trace, typed
quiescence, receiver-exit cleanup, retirement and reuse, and density evidence.
Only after those proofs pass may runtime and public builders mint
`AttachedFragment` and install the attached mailbox arm. That authority join
completes V1a.

The evidence boundary is defined in ADR 0041, including the required pinned-OTP
nested map, fun, signal, cross-scheduler, collection, yield, suspension,
cancellation, and ETF fixture. C2 reuses the V1a process carrier for the
remaining `OffHeapTerm` families and timer, distribution, ETS, persistent,
native, socket, resource, configuration, and other durable subsystems, and
selects sharing, integration, adoption, and placement policy. Remaining flat
term families, dynamic generated statepoints, and code lifetime remain later
verticals. They may proceed from this inventory without preserving an owning
value in execution storage.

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
- repository searches for current owning `Term` and `OffHeapTerm` storage find
  only public boundary adapters that are scheduled for deletion in the same
  migration series.
