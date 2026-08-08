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
private `Copy`, no-drop `ExecutionWord`. `RegionSet`, process heap blocks,
Fragments, exact literal owners, and exact manifests own storage. A deferred
family survives only in an owner-level descriptor.

## Running and stopped execution holders

| Current holder | Current ownership and root law | Selected authority | Deletion or conversion prerequisite |
| --- | --- | --- | --- |
| `dreamvm_term::Term` | The word owns its tagged payload; clone and drop perform family work. Raw words are `!Send + !Sync`. | Private `ExecutionWord`; ownership moves to `RegionSet`, Fragment, literal, or manifest. | Every execution holder uses the word; each family has a flat form or owner descriptor; the old owning clone and drop paths are deleted. |
| `dreamvm_gc::ProcessHeap::{young, old}` | The safe backend retains `Vec<Term>` snapshots. The arena backend separately owns cons regions plus stable boxed owners and a ledger. | `region-set-v1` process blocks containing `execution-word-v1` and `object-header-v1`. | V1a changes the safe backend atomically; V3 replaces the old arena, ledger, and snapshot control after density and collector evidence. |
| `dreamvm_gc::Rootset` | Retains `Vec<&mut Term>` for collector rewriting. | `root-inventory-adapter-v1` yields mutable `ExecutionWord` slots. | V1a converts every provider and collector entry together; no independently assembled owning root set remains. |
| `dreamvm_sched::root_inventory::{RootScope, RootInventory, LegacyRootsetAdapter}` | `RootInventory` is the production classification authority; `LegacyRootsetAdapter` converts it to the current `Rootset`. | `RootInventory` remains authoritative and gains the versioned execution-word adapter under an abstract exclusive execution/collection authority. | V1a deletes `LegacyRootsetAdapter` after running, hibernate, taskless, and native-zero count and poison proofs pass. C3 later makes `RunLease` the sole authority mint without changing the adapter. |
| `dreamvm_interp::ProcessImpl` X registers and Y stack | `x_regs` and `y_stack` retain owning `Term` values. | Process-resident `ExecutionWord` banks under `RegionSet` and the exclusive execution authority. | V1a converts both banks, their live extents, hibernate shapes, and every opcode accessor using the compatibility authority; C3 later replaces only that mint with `RunLease`. |
| `ProcessImpl` dictionary, exception, pending apply, yielding BIF, caught stacktrace, and pending exception | These fields retain `Term`, `Exception`, or continuations whose own fields contain terms. The interpreter's `gc_root_authorities` split enumerates them. | `ExecutionWord` fields named by `RootInventory`; owner-only state remains behind typed authorities. | V1a converts the complete arbitrary-term state and proves every lifecycle variant. |
| `dreamvm_error::Exception` and `OffHeapException` | `Exception` owns reason, arguments, trace, and error-info terms. `OffHeapException` duplicates the shape with `OffHeapTerm` for dirty transfer. | Process exceptions use `ExecutionWord`; escaped exceptions own a Fragment or explicit owned boundary value. | V1a converts resident exceptions. C2 replaces the detached parallel shape with Fragment-backed ownership. |
| `dreamvm_error` yielding BIF continuations | Continuation implementations retain `Term` fields and vectors and expose mutable roots. | Process-owned continuation fields use `ExecutionWord`; opaque async state uses owned Fragment inputs and outputs. | V1a migrates all term-bearing continuation fields and exhaustive root visitors. |
| `dreamvm_process::ProcessRareState` | Retains I/O option terms, pending dictionary writes, deferred builders, and detached reply cells. | Resident values use `ExecutionWord`; reply cells and deferred external work own Fragments. | V1a converts resident roots. C2 converts reply and builder detachment after cancellation and receiver-exit proofs. |
| `dreamvm_process::InboxEntry` | Resident messages and sequence-trace labels may own `Term`; staged entries own `OffHeapTerm`. `Inbox::visit_roots_mut` exposes resident heap-bearing slots. | Resident roots use `ExecutionWord`; staged and off-heap entries retain exact Fragments attached through `RegionSet`. | V1a converts resident entries and every staged migrated list or tuple. C2 replaces staged detachment for all remaining families and completes selective-receive, escape, and retirement policy. |
| `dreamvm_process::Signal` | Reasons, request ids, and messages use `Term`; enqueue relies on `detach_payloads` to make the same type detached before handoff. | Signal payload fields carry Fragment-backed owned values or identity-only fields by type. | C2 replaces procedural detachment with a type-level boundary and covers every signal arm. |
| `dreamvm_process::TrapFuture` | An opaque `Send` future returns `Result<Term, Exception>` and may capture graph ownership that the root inventory cannot inspect. | Producer captures and results own a call Fragment, detached Fragment, resource, or exact native statepoint. | The producer API changes before a Copy word can cross this boundary; opaque capture is rejected during V1a unless explicitly owned. |
| `dreamvm_process::SpawnIntent` | MFA arguments and failure payloads use detached `OffHeapTerm` values. | Spawn intent owns one or more exact Fragments and explicit identity capabilities. | C2 converts every arm and proves spawn rejection, target death, and cross-VM classification. |
| `dreamvm_sched::Task` and scheduler process storage | `Task` owns `ProcessImpl`; pool and process-kernel splits classify task, detached, and native roots. | One resident owns the word banks and `RegionSet` under a non-cloneable `RunLease`. | V1a converts term slots under a temporary authority minted from the existing exclusive mutable task/process boundary. C3 installs the resident and makes `RunLease` the sole mint without changing the word or root schema. |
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
`OpaqueTrapCapture` and opaque native owners are blockers until producer APIs
expose an exact owned or statepoint boundary.

## Term-family interiors

| Family or interior | Current owner | Version 1 disposition | Deletion prerequisite |
| --- | --- | --- | --- |
| `ConsCell { head, tail }` | Per-cell box, slab owner, process arena, or detached atomic cell depending on allocation mode | Two adjacent flat `ExecutionWord` fields in a process block or Fragment segment | V1a covers all list operations and removes legacy cons admission; V3 deletes slab and address-bit ownership. |
| `Boxed::Tuple` | Stable boxed owner containing a term vector | Header plus flat `ExecutionWord` fields | V1a covers all tuple operations and deletes the tuple owner descriptor and ledger seams. |
| `SortedMap(Vec<(Term, Term)>)` | Stable boxed map plus recursively owned keys and values | Later flat-map header words or an explicit owner descriptor | Its scanner, comparison, hashing, ETF, and mutation paths use one representation and forced moving-GC proof. |
| `HamtMapStorage`, canonical key schedules, and iteration snapshots | Shared `Arc` persistent storage with `Term` keys, values, and cached term vectors | Detached-only `owner-descriptor-v1` until a persistent store representation proves that no immutable interior hides a process address | A process-local scanner or redesigned explicit store passes identity-order, equality, hash, iteration, and cross-thread proofs. |
| `FunClosure::env` | Stable boxed fun with `Vec<Term>` environment | Headered shell with declared execution-word slots plus identity and code leases | Environment scanner, local-fun provenance, reload, ETF, and call proofs pass. |
| `NativeRecord::fields` | Stable boxed record with term fields | Headered shell with declared field slots and exact definition/literal lease | Record comparison, hash, ETF, atom-order, reload, and forced-GC proofs pass. |
| Big integer and float | Stable owning box | Header plus inline scalar or digit words | Arithmetic, comparison, formatting, ETF, allocation, and forced-GC evidence delete their descriptors. |
| Pid, port, ref, and magic-ref shell | Stable box retaining canonical identity or `VmIdentityDomain`; magic values retain a payload | Fixed header words plus exact identity and magic leases where needed | ADR 0040 semantics, terminal domains, hashing, routing, ETF, and two-VM proofs pass. |
| Binary, bit binary, and match context | Stable shell retaining shared backing and windows; match context is mutable | Shallow header plus exact binary lease; match context remains unique or pinned | Window, sub-binary, matching, suspension, final-release, and forced-GC proofs pass. |
| Resource | Stable shell retaining `ResourceRef` or native generation lease | Shallow header plus exact resource manifest lease | Close, finalizer, panic, reload-generation, and destructor-once proofs pass. |

Every deferred row uses a typed owner descriptor. No owning legacy payload is
stored after an object header in a process block or Fragment segment.

## Detached and durable holders

| Current holder | Current boundary and owner | Selected authority | Deletion prerequisite |
| --- | --- | --- | --- |
| `dreamvm_term::OffHeapTerm` | Deep-copies heap-backed structure into a detached per-node graph and certifies `Send + Sync`. | Canonical `fragment-v1` owner or an explicit standalone resource. | V1a removes it from every migrated list or tuple boundary. C2 converts every remaining row below, then deletes graph-shaped `OffHeapTerm` and ambient atomic allocation. |
| `dreamvm_ir::{Operand::Literal, Instruction::SelectVal, DreamModule, ModuleMetadata, RecordFieldDef}` | Lowering detaches literals and metadata into `OffHeapTerm`; an `Arc<DreamModule>` owns one code generation. | Exact literal Fragment or immutable literal owner retained by `CodeBinding`. | V1a converts exact literals containing migrated lists or tuples through the minimum Fragment path. Remaining family materialization and current/old generation, reload, purge, and stale-ticket proofs finish in C2 and the code-lifetime vertical. |
| `dreamvm_code_server::{PendingModule, ModuleEntry, CodeServer}` | Current, old, and pending generations retain `Arc<DreamModule>` and therefore detached literals. | Exact VM-generation `CodeBinding` owns literal and text leases; live frames retain that binding. | Code-lifetime vertical covers on-load staging, publication, reload, soft and hard purge, and shutdown. |
| `dreamvm_ets::Stored`, hash shards, `OrderedKey`, and AVL nodes | Tables retain detached keys and objects in `OffHeapTerm`; lookup copies into the caller's arena. | Table-owned Fragments or an ETS-specific exact store using the same Fragment and manifest contracts. | C2 proves copy-on-insert/read, set and bag equality, ordered-set numeric ordering, fixation, traversal, and table teardown. |
| ETS compiled match-spec source, IR literals, TLS bindings, and cache | Source/cache owners are detached, while compiled patterns, expressions, and binding slots retain ordinary `Term`. | Exact table or compiled-program owner with Fragment-backed literals; invocation bindings are process `ExecutionWord` roots. | Compile, cache eviction, magic-ref recovery, execution, exception, and cross-VM proofs cover every literal and binding slot. |
| `PersistentTermTable` maps and snapshots | Keys and values are `OffHeapTerm`; get copies into the caller arena. | VM-local persistent Fragment or exact immutable store. | C2 proves put, put_new exact equality, get/all copy behavior, replacement, erase, memory accounting, and teardown. |
| `dreamvm_timer::LiveTimer` | Destination and message are detached `OffHeapTerm`; `TimerRootAuthority` claims zero mutable roots. | Timer owns exact Fragment payloads and identity capabilities. | C2 proves cancel/fire races, exactly-once delivery or retirement, scheduler movement, and VM teardown. |
| `dreamvm_resources::Resource` and native resource allocations | `Arc` or exact native generation/type leases own external state. Resource state can retain detached values. | Manifest resource leases remain external to word storage. | Resource descriptors and manifest entries prove close, finalizer, panic, generation reload, and destructor-once behavior. |
| `CrossSchedSignal` and reply cells | Cross-scheduler queues retain `OffHeapTerm` messages, reasons, ids, results, and dictionary-key requests. | Move-only signal records own Fragments and exact reply capabilities. | C2 converts every variant and proves FIFO, priority, cancellation, owner death, and migration flush. |
| `DistEvent` and distribution inboxes | VM-local queues retain detached message, trace, exit, monitor, and request values. | Distribution ingress owns source-classified Fragments until attachment or retirement. | C2 plus ADR 0040 prove wire provenance, peer binding, node down, queue drain, and two-VM isolation. |
| `NativeMessageInbox` | Pid and registered-name messages retain `OffHeapTerm`. | Per-VM inbox entries own Fragments. | C2 converts production and fallback paths and proves registered-name resolution, target death, and VM teardown. |
| `SocketDeliveryRegistry`, pending deliveries, and `SocketMessage` | Registrations retain socket terms; framed payloads and scheduler-side builders mix detached and resident terms. | Registry owns bytes/resources; scheduler conversion builds a Fragment or resident result under an explicit call scope. | C2 covers active/passive transitions, deferred HTTP builders, cancellation, close/error ordering, and registry teardown. |
| Native trap resume and result records | Scheduler-side trap send state and results retain `Term` or `Exception`. | Owned call Fragment on suspension; process `ExecutionWord` only after re-entry validates the resident and owner epochs. | Producer APIs, cancellation, stale re-entry, and native statepoint proofs pass. |
| Public `OwnedTerm` and the Rustler-shaped call arena | `OwnedTerm` currently wraps detached ownership; the call arena retains owning `Term` roots behind branded handles. | `OwnedTerm` owns a sealed Fragment; call handles point to rewritable root slots or frozen process/call-fragment storage. | V1a converts migrated list and tuple owners and proves borrow, allocation, nested return, panic, and thaw-time collection. C2 removes the remaining `OffHeapTerm`-backed owned families. |
| VM settings containing term values | Cold configuration may retain `OffHeapTerm`, such as error logger format depth. | VM-local owned Fragment or a typed scalar configuration. | C2 converts each term-bearing setting and VM teardown path. |

## Detachment and transfer frontiers

| Frontier | Current operation | Required replacement contract |
| --- | --- | --- |
| Process-to-process send | Detach or destination-copy the sender graph, then stage or install it in the receiver inbox. | Build one self-contained Fragment; attach before publication; preserve sender observation and selective-receive ordering. |
| Signal enqueue | Mutate `Signal<Term>` in place through `detach_payloads`. | Construct a signal type whose payload owner is explicit before queue admission. |
| Cross-scheduler handoff | Put `OffHeapTerm` into `CrossSchedSignal`, native, timer, socket, or distribution queues. | Move Fragment authority with the record; a raw execution word never crosses alone. |
| Trap, async, dirty, and fiber suspension | Capture or return `Term` through opaque futures and continuation objects. | Convert before suspension to an owned Fragment, resource, or descriptor-certified native statepoint. |
| Spawn | Retain detached arguments or failure terms in `SpawnIntent`. | Spawn record owns exact Fragments and transfers or retires them once. |
| ETS insert and read | Detach into the table; copy out to the caller arena. | Table acquires a self-contained Fragment or exact store entry; read explicitly builds in caller storage. |
| Persistent term put and get | Detach on put; copy on get. | Persistent owner acquires/replaces an immutable Fragment; get builds in caller storage. |
| Timer start, cancel, and fire | Timer retains detached destination and message. | Timer owns one Fragment capability through exactly one fire, cancel, or teardown result. |
| Module lowering and code publication | Detach literals into `DreamModule`; JIT copies Terms into materialization stores. | Exact literal owner and generation lease enter one `CodeBinding`; native code retains the binding, not a raw address. |
| Public owned conversion | Detach a raw `Term` into `OwnedTerm`. | Seal a call or detached Fragment and expose only the owned wrapper. |
| Cross-VM movement | `transfer_term_to_vm` rebuilds identities and graph storage, with an `OffHeapTerm` wrapper for detached input and output. | Destination factory externalizes known-source Internal identities, reacquires leases, builds a destination Fragment, and never reinterprets a source owner slot. |

V1a implements `fragment-v1` build, seal, unique movement, attachment
retention, and consuming retirement for every migrated list or tuple that
reaches a literal, public-owned, message, scheduler, thread, or VM frontier in
this table. It cannot send that migrated graph through `OffHeapTerm`. A
frontier not yet capable of that conversion rejects before an `ExecutionWord`
escapes. C2 completes the same table for every remaining family and selects
shared, integration, adoption, and placement policy.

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
| `MigrationWord` and safe word backend | Proves the selected bit encoding, strict-provenance projection, stale-ticket rejection, and complete-scan reuse premise. | `dreamvm-term` and `dreamvm-gc` | Rename or replace with the private production `ExecutionWord`; no proof-only constructor remains reachable from production. |
| `legacy_family_bridge` | Exhaustively classifies families and their trace or manifest obligations. | `dreamvm-term` | Retain the classifier, but replace owning per-object payloads with `owner-descriptor-v1` before V1a. Delete each family arm after its migration. |
| `LegacyProcessTerm` and `LegacyDetachedTerm` | Move-only wrappers around current `Term` and `OffHeapTerm`. | `dreamvm-gc` | Replace with owner-level RegionSet and manifest descriptors before a production word constructor. |
| Zero-sized migration witness in `ProcessHeap` | Proves feature composition without changing layout or production storage. | `dreamvm-gc` | Replace with real `region-set-v1` authority in V1a. |
| `LegacyRootsetAdapter` | Converts typed inventory to `Rootset<&mut Term>`. | `dreamvm-sched` | Replace with `root-inventory-adapter-v1` in V1a. |
| V1a exclusive-access compatibility mint | The current scheduler already has an exclusive mutable task/process collection boundary, but not C3's final resident or production `RunLease`. | `dreamvm-sched` and `dreamvm-gc` | Mint the abstract root-adapter authority only from that borrow during V1a. C3 makes `RunLease` the sole mint and deletes this bridge without changing `root-inventory-adapter-v1`. |
| `external_manifest` nucleus | Proves typed consuming lease ownership and cold conservation counters, but is not paired with real Fragment storage or RegionSet. | `dreamvm-term` | V1a binds it to the minimum list/tuple Fragment, literal, public-owned, and reached cross-boundary paths. C2 completes concrete descriptors, remaining owners, and every durable frontier. |
| `OffHeapTerm` | Certifies a detached graph using the current per-node owner representation. | `dreamvm-term`, with boundary owners in each subsystem | C2 converts every detached holder and frontier, then deletes the type and atomic allocation mode. |
| `LegacyOwningTermAbi` | Makes every generated native entry declare dependence on owning `Term`. | Interpreter and native backends | Native statepoint vertical adopts the versioned word and binding contract; old ABI then disappears. |
| Current `unsafe-arena` | Moves cons only and retains stable boxes, ledger, bit-48 ownership, fixed slabs, and ambient allocation. | `dreamvm-term` and `dreamvm-gc` | V3 supplies a fresh flat-region implementation and ADR 0009 evidence, then deletes every old mechanism. |
| Static statepoint schema | Proves data shape and verification without runtime storage or binding authority. | `dreamvm-native-statepoint` | Native vertical binds it to runtime admission, roots, spills, exits, and exact `CodeBinding` leases. |
| JIT material store, raw-address registry, and retired graveyard | Keep owning terms and native addresses alive indirectly. | `dreamvm-jit-cranelift` and code-lifetime owner | Code-lifetime vertical installs independently owned text and exact literal/binding leases, then deletes all three backstops. |

## Atomic V1a implementation boundary

V1a is the smallest production slice because any BEAM term can occupy any
process execution slot. One commit under the migration feature must convert:

1. `ProcessHeap`, `Rootset`, and the `RootInventory` adapter to the versioned
   word and owner contracts, using the V1a exclusive-access compatibility mint
   rather than waiting for C3's resident and `RunLease`.
2. `ProcessImpl` X and Y banks, Y frames, exception and stacktrace state,
   dictionary, pending apply and BIF state, deferred builders, pending writes,
   I/O options, and resident inbox roots.
3. Every interpreter and non-native runtime constructor, projector,
   comparator, hasher, formatter, matcher, ETF path, and copier needed by
   arbitrary nested lists and tuples.
4. Owner descriptors and scanners for every deferred family, with HAMT
   detached-only and exact binary, resource, magic, identity, literal, and
   legacy leases.
5. The minimum `fragment-v1` build, seal, unique transfer, attach, retain, and
   terminal-retire path with exactly-once manifest release from `Building`,
   `SealedUnique`, and `InTransit`. The versioned state machine and manifest
   tests also freeze final `SharedImmutable` owner release before C2 adopts
   sharing at the remaining durable boundaries.
6. Exact literal, public `OwnedTerm`, public-call, process-message, thread,
   scheduler, and VM conversion for every migrated list or tuple at each
   boundary reached by the vertical.
7. `RootCategory::NativeStatepoint` in its versioned `Zero` form, with
   `Dynamic(ExecutionWord slots)` rejected until the post-term native slice.
8. Fail-closed rejection of the old arena and every generated native entry.

The evidence boundary is defined in ADR 0041. C2 completes Fragment adoption
for the remaining `OffHeapTerm` families and durable subsystems and selects
sharing, integration, adoption, and placement policy. Remaining flat term
families, dynamic generated statepoints, and code lifetime remain later
verticals. They may proceed from this inventory without preserving an owning
value in execution storage.

## Completion and maintenance rule

C0 is closed for this half of the architecture when ADR 0041, the term design,
the `dreamvm-term` and `dreamvm-gc` scopes, and this inventory state the same
versioned contracts. C1 begins only after that agreement.

The inventory is complete at the core checkpoint when:

- no running or stopped holder contains an owning term value;
- every zero-root class has a typed owner or impossibility proof;
- every detached holder owns a Fragment or explicit external resource;
- every native materialization and spill retains exact word, storage, and
  binding authority;
- every temporary bridge above has reached its deletion prerequisite; and
- repository searches for current owning `Term` and `OffHeapTerm` storage find
  only public boundary adapters that are scheduled for deletion in the same
  migration series.
