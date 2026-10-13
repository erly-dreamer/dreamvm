# Runtime authority protocols

## Status and purpose

This document defines the target contracts for the runtime architecture
ceiling-removal program. It gives prototypes one vocabulary for ownership,
lifetime, publication, migration, native reconstruction, and code retirement.
ADR 0043 closes the PID, resident, ingress, wake, close, and transfer portion
of this target. ADR 0045 closes the same-process Rust-to-BEAM consumer of the
resident, mailbox, run-lease, root, and binding authorities. This document does
not generally describe the current production implementation and does not
select a tournament layout. One named precursor is current: a VM constructed
with the unreachable P3 service pairs that backend to its sole code server,
and the code server retains an unissued exact-generation seal only after the
complete load publication transaction. The service directory, binding open,
literal/material-owner join, and generated consumer remain target contracts,
not implemented authority.

ADR 0049 fixes the term portion of this target: coallocated B5 is the sole
production owner; Slice 5b converts every reachable durable holder and installs
only `Heap(ExecutionWord)` in the resident mailbox; Slice 5c may separately
select and open attachment from current-main evidence; and C2 optimizes policy
only.
No generic `OffHeapTerm`, owning-`Term` carrier, conversion authority, dormant
5b attached arm, or holder migration survives the 5b cut. Slice 5b has exactly
three qualification clocks: owner generation, scope epoch, and neutral
nonwrapping `DescriptorSlotGeneration`. That third clock qualifies cold
descriptor payloads and references without creating attachment occupancy,
publication, or receipts.

Accepted ADRs own the selected contracts, while current crate designs remain
authoritative for production behavior until a replacement is measured and
integrated. In particular, changes to term representation, scheduler ownership,
delivery, Rust interop, AOT publication, or identity provenance must amend or
supersede the relevant ADR in the same functional commit that changes
production behavior.

This design freezes three things before prototypes begin:

- the authorities that must remain distinct;
- the state transitions and safety properties every candidate must preserve;
  and
- the evidence required to select a physical representation.

The [runtime architecture ceiling-removal plan](../plans/runtime-architecture-ceiling-removal.md)
owns sequencing, measurements, migration, and deletion.
The [native execution contract](native/native-execution-contract.md) closes
the product, generation-seal, and binding-open portion of this target without
claiming production adoption.

## Authority model

The target runtime separates semantic context, storage lifetime, mutation,
cross-thread admission, execution, and native text. The names below are
conceptual roles. A prototype may combine several roles in one allocation or
split one role across private types, but it cannot merge their authority.

| Role | Owns or authorizes | Does not authorize |
| --- | --- | --- |
| `VmTermContext` | VM-local atoms, identity projection, literal lookup, and semantic tables | Keeping a term graph alive or routing by itself |
| `RegionSetOwner` or detached `TermStorage` | One process's direct spaces and cold descriptor slots, or one detached backing and its exact roots and manifests; any selected attachment occupancy remains a 5c extension | Concurrent process mutation or VM semantic identity |
| Root scope | Call-scoped, GC-safe access to public borrowed terms | Suspension, escape, or exposure of private execution words |
| Fragment | One self-contained transferable term graph and its external manifest | References into a mutable sender or receiver heap |
| `ArrivalCell` | Stable delivery admission, PID generation, route epoch, close state, and wake publication | Access to the mutable resident process body |
| `ResidentBody` | Lifecycle, heap, stack, one mailbox, one active execution mode, suspended execution state, and cold process state | Cross-thread mutation without a run lease or a second process lifecycle |
| `RunLease` | Exclusive scheduler mutation of one resident body | Concurrent activation or implicit ownership of ingress |
| `ResidentOps` | Call-scoped semantic effects and owned observations for the executing resident and explicitly addressed peers | Raw resident or table access, borrowed resident escape, thread transfer, queue or movement authority |
| `ProcessServices` | Narrow scheduler and VM registry, timer, resource, distribution, host, code, and topology operations | Resident ownership, arrival admission, queue membership, close, or transfer |
| Child admission | One exact host child request from private reservation through activation, reply, claim, or close | Whole-scheduler mutation or construction of another PID |
| Query terminal | One exact substrate request and one success, stale, cancellation, close, or teardown result | Routing by numeric scheduler home or unleased resident access |
| `StatepointDescriptor` | Static reconstruction, synchronization, effect, source, and action metadata | Mutable process state or code lifetime |
| `ExecutionState` | Borrowed cursors, cached values, and hot state for the process under the current run lease | Ownership of the heap, stack, resident body, or state after publication |
| `NativeExitRecord` | Cold payload for a typed side exit | Routine helper-call state materialization |
| `TextArtifact` | Immutable native text and native-offset metadata | VM-local literals, imports, exports, or code-generation policy |
| Code-server generation | Current and old generation lifecycle plus the exact module and literal owner | Native text storage, service binding-directory ownership, or activation lifetime |
| `NativeCodeService` | One VM-local bounded artifact store and binding directory; it mints `BindingOpen` only from an exact code-server generation capability | Module-generation lifecycle, literal ownership, or execution admission |
| `CodeBinding` | Exact imports, helpers, dispatch, epochs, and leases on the code-server-owned literal owner and compatible text | Owning the module generation, literal storage, or activation |
| `CodeBindingLease` | One active native activation or suspended continuation | Generation lifecycle, service-directory mutation, or another activation |

Semantic equality, ordering, and hashing are separate from routing authority.
A VM-domain capability may authorize a local route, but it cannot become an
observable equality, order, hash, display, or wire field.

## Term spaces and directed reachability

The target execution word is copyable and non-owning. Registers, stack slots,
heap fields, native spills, and message roots copy one word. A validated storage
owner keeps every reachable object and external payload alive. This target does
not yet choose absolute pointers, owner-relative offsets, or a hybrid encoding.

A live process can read several spaces through one access context:

- its mutable process heap;
- exact-generation module literals; and
- declared external binary, resource, identity, and finalizer payloads; and
- immutable fragments only if 5c separately selects attachment.

Reachability is directed:

| Source | Allowed ordinary edges | Forbidden ordinary edges |
| --- | --- | --- |
| Process heap | Its own heap, exact-generation literals, external payloads, and any 5c-selected attached immutable fragments | Another mutable process heap |
| Transferable fragment | The same fragment and external payloads in its manifest | Sender or receiver heaps and unrelated fragments |
| Literal generation | The same immutable literal generation and declared external payloads | Process heaps and short-lived fragments |
| Detached owner | Its self-contained fragment, or an explicitly pinned exact literal generation | Unpinned VM storage and mutable process storage |

Segment provenance must be recoverable without a universal object-table lookup
on every tuple, list, or boxed projection. A detached value that retains a
literal pins the exact generation or copies the literal into its own fragment.
Cross-context maps use canonical keys or retain the complete term context and
storage lifetime needed by their keys.

The address encoding and collector remain separate decisions. Each candidate
must demonstrate projection, validation, collection, literal access,
generated-code access, and a safe backend. A 5c attachment candidate must also
demonstrate Fragment attachment. Guessing storage ownership from an arbitrary
address without a validated region contract is not an accepted design.

## RegionSet ownership and publication

One process-owned `RegionSetOwner` lives inside that process's `ProcessHeap`.
It replaces the safe young and old vectors and feature-gated `HeapRegions` in
the atomic V1a holder conversion. It is never an additive sidecar, a member of
`ProcessRareState`, or state found through a scheduler or PID-indexed table.
Fixed hot process-space authority is present for every process. Descriptor
slots use lazy paged cold storage in 5b. Attachment storage remains a separate
5c selection.

Completed Slice 4 is the private term-only owner core, not that physical
embedding. It joins the publication marker, two stable prototype direct
spaces, and a lazy cold directory as one move-only value. Its guarded
append-only transaction publishes one complete sole-owner Fragment payload
before minting a move-only nonowning capability. Borrowed projection and an
allocation-free immediate tuple-and-cons scan remain private proof machinery.
It has no public or mailbox consumer, retirement, reuse, or sharing authority.
`ProcessHeap` changes only in the atomic 5b replacement, which replaces legacy
storage rather than adding an optional or parallel sidecar.

The current by-value process record may require a lazy move-stable owner. A
boxed C3 resident can reopen inline placement. The 128-byte Slice 4 semantic
prototype selects neither. Lazy versus inline placement, page shape, 48-byte
and 64-byte layout controls, and tiny-fragment packing remain private measured
variants rather than contract sizes.

Three nonzero, nonwrapping clocks remain distinct:

- owner generation identifies one `RegionSetOwner` lifetime;
- scope epoch identifies one projection, collection, or publication scope; and
- `DescriptorSlotGeneration` identifies one cold descriptor-slot lifetime and
  advances only on reuse.

Exhaustion terminalizes the relevant owner, scope source, or slot. A global
manifest-proof epoch cannot substitute for these clocks.

In 5b, exclusive owner or collection authority installs one complete
descriptor payload while its slot is unreachable, assigns or advances the
nonwrapping `DescriptorSlotGeneration`, and only then permits a qualified
reference. Projection revalidates the owner generation, scope epoch, slot
generation, payload kind, bounds, exact object start, and shape. A reference
owns no receipt. `RegionAttachment`, publication guards, attachment occupancy,
attachment generations, and attachment-specific owner state remain 5c concerns
with no implementation. If 5c selects attachment, it may extend the same neutral slot-
generation law only after fresh trace, quiescence, cleanup, retirement, reuse,
and density evidence.

Direct process projection stays independent of this cold machinery. It uses
only fixed owner-local process-space authority and exact-start metadata. It
does zero attachment-page or VM-domain work and no lookup, lock, reference
count, allocation, atomic operation, counter update, or VM-count-dependent
branch. Observability records focused descriptor or stopped-owner events and
is absent from ordinary projection. A selected 5c attachment may add its own
cold observations.

The first three C1 slices freeze contracts, compact tuple and cons backing,
root identity, and VM domain state, and mint no attachment capability.
Slice 4's private guarded append-only installation, receipt, projection, and
immediate scan are deleted; repository history retains them. They never
supplied process-heap embedding, a production constructor, mailbox
integration, retirement, reuse, or a sharing policy. Both
Slice 5a proof
packets now supply the typed full-scan seal and its non-authoritative,
owner-bound shallow word adapter. Slice 5b atomically replaces all legacy heap
and holder authority and installs only `Heap(ExecutionWord)` in the resident
mailbox. Slice 5b supplies the complete major or explicit full trace needed for
descriptor retirement and reuse. If 5c selects attachment, it extends that
trace with typed quiescence, receiver-exit cleanup, attachment retirement and
reuse, current-main layout, and density evidence before opening public and
inbox zero-copy attachment. Holder correctness is already complete in 5b.

The VM identity runtime-owner group claims one term domain exactly once, and
one shared `Environment` owns its `TermDomainState`, including open, closing,
and terminal state, nonwrapping generation coordination, and terminal-state
coordination. Each scheduler holds one non-cloneable term-domain lease.
`TermDomainState` never owns, discovers, or projects process RegionSets.
Closing nonblockingly seals new lease, target, epoch, and descriptor-slot
admission. After 5b embeds the owner, each scheduler drops its scheduler-owned
`ProcessHeap` values, their embedded `RegionSetOwner` values, and its other
local term stores before releasing that lease. If 5c selects a publication
guard, its accounting extends `TermDomainState`, the guard borrows the same
lease, and closing drains it before lease release. The final lease closes and
terminalizes the term domain exactly once. Identity terminalization occurs
only afterward. A retained identity projection can read the final identity
snapshot, but neither identity mutation nor term publication reopens.

## Public root scope

Public Rust terms remain call-scoped handles. Their logical lifecycle is:

```text
Created -> Active -> Borrowed -> Active -> Closed
                  -> Projected value -> Active
```

Allocation or a runtime call that may collect is permitted only when every live
logical term is represented by the selected root mechanism. After collection,
the scope either observes rewritten roots or uses storage whose address did not
move. A raw structural borrow cannot cross that boundary unless its backing is
proven stable by the type contract.

The following rules hold for every physical root candidate:

- a borrowed term cannot outlive its scope;
- a scope cannot suspend, migrate to another process, or become an owned term;
- allocation cannot invalidate a live public handle silently;
- borrowed slices refer only to storage stable for the slice lifetime;
- asynchronous, thread, dirty, and fiber work receives owned terms or
  resources; and
- an escaped result is built into an authorized process, call, message, or
  detached storage owner.

The tournament compares GC-rewritable root slots, Rust-enforced borrow and
freeze, call-fragment allocation while process storage is frozen, and nonmoving
structural borrowing. The public semantic contract is selected here. Its
physical backing is not.

The safe shadow follow-on makes the negative authority boundary executable.
Structural borrows and freeze scopes cannot escape their call, conflict with
mutation and collection authority, and cannot cross the modeled DREAM
suspension boundary that requires owned `Send + 'static` state. Process-typed
marker controls reject different classes at compile time and validate the
exact owner id at runtime. Those markers are a bounded proof, not a proposal to
mint one nominal Rust type per process. Production re-entry also validates VM
identity, PID generation, directory generation, and owner epoch dynamically.
This is a narrow runtime-boundary claim, not a claim that Rust forbids every
`.await` while any borrow is live.

## Fragment and manifest lifecycle

A fragment owns one flat, self-contained term graph plus a manifest of external
payload leases. The private kernel has one transfer transaction: the inactive 5b precursor
consumes a private heap-copy transit into a complete replacement B5 allocation
and never borrows attachment authority. Slice 5b uses build, seal, heap-copy transfer and
installation, share, and retirement states only:

```text
Building -> SealedUnique -> HeapCopyTransit -> Retired after heap-copy installation
                  |
                  +-> SharedImmutable -> Retired after copies or owners end
```

`Building` is private and mutable. Construction failure releases every manifest
entry already recorded. Sealing validates graph bounds, directed reachability,
the root offset, and the external manifest before publication.

The implemented heap-copy precursor admits the portable immediate, tuple,
cons, finite-float, canonical-bignum, VM-local `Ref`/`Port`/`Pid`,
self-describing NativeRecord, and validated Binary/BitBinary, Resource, and
MagicRef families.
Binary manifest entries join exact structural loci to frozen owners before the
copy reacquires each distinct locus into a fresh B5 support slot. Inline
binaries need no manifest entry. Resource manifest entries likewise join exact
structural loci before the copy clones each owner into one fresh cold `0x87`
descriptor and qualified `INITIAL` slot. Same-locus aliases share that Arc
edge, while pointer-equal distinct loci remain distinct. Rollback and receiver
loss retire the contained source without invoking explicit close.
MagicRef manifest entries join exact structural loci before the copy clones
each complete Ref and payload shell into one fresh cold `0x84` descriptor and
qualified `INITIAL` slot. Rollback and receiver loss invoke neither save nor
recovery. Historical 5c transfer and attachment remain empty-manifest-only.
NativeRecord
sealing resolves module, name, ordered field-name, and value atoms through the
canonical registry. Its exact export bit and values-only child range enter the
existing resident descriptor without a definition lease.
Its lexical destination stamp binds one live VM, owner generation, and scope
epoch. Failure, cancellation, receiver loss, and unwind retire the transit
instead of returning it, while the destination and caller-supplied roots stay
exact. The final live-stamp check is the admission versus close linearization:
an Open result lets that already-admitted transaction finish. Physical
publication linearizes later at the sole owner-handle swap. Only contained
terminal retirements follow that swap.
The supplied roots are a bounded test cohort, not proof that the runtime's
whole `RootInventory` was presented. No runtime consumer mints this path.
The local identity payload is a validated numeric shell, not a node and
creation snapshot. Same-VM admission materializes it against the exact
Fragment VM. External ordinary identities and identity lease manifests remain
open. The private MagicRef manifest and copy join retain the exact full shell
per structural locus, but have no runtime consumer.

Only `SealedUnique` can transfer without shared ownership. Sharing makes the
fragment immutable. Slice 5b copies every resident destination into its heap,
so no attached state, publication guard, generation, or receipt exists.

Slice 5c may select attached-unique, attached-shared, and integration states
only after fresh current-main evidence; none of them exist today. A selected attachment must extend the
neutral `DescriptorSlotGeneration` qualification and atomically publish the
complete occupancy before minting a handle. If a subterm then escapes a
mailbox entry, the selected policy must retain or integrate it without losing
its root. Retained bytes, live bytes, root offsets, age, and compaction work
decide that later policy; none is a current schema or bound.

Every binary, resource, external identity, and finalizer lease enters the
manifest exactly once. Retirement either transfers a lease into another
validated owner or releases it exactly once. Dropped sends, failed builds,
selective receive, collection, integration, process exit, VM teardown, and
panic paths all obey the same rule.

Direct fragment construction is allowed only for a consuming builder or fresh
unpublished data with proven non-aliasing and no sender observation. An ordinary
BEAM send whose sender retains the value copies its graph once into a fragment.

The safe shadow
[fragment ownership tournament](../perf/experiments/term-fragment-tournament.md)
now exercises this lifecycle without changing production storage. It retains
exact flat construction for known-size graphs, chunked relative construction
for self-contained segment adoption, and seal-time swizzling only as an
unknown-size compacting control. Its slack-heavy escape distinguishes whole
owner retention, a 16-word adopted segment with nine live words, and exact
nine-word collector integration. VM-bound tickets reject cross-VM attachment;
an explicit boundary copy creates destination ownership while preserving
external provenance. Every live and dead binary, resource, and literal
manifest entry has one final release owner. Production remains blocked on a
real fragment header, mailbox attachment, collector policy, and lease APIs.

The feature-gated
[unique Fragment lifecycle precursor](../perf/experiments/term-fragment-unique-lifecycle.md)
joins the real structural backing to VM-wide owner generation and an exact
validated local manifest. Private proof builders can populate it only with
joined binary owner entries; ordinary admitted graphs keep it empty. Its
consuming owner reaches `Building` and `SealedUnique`; a nonempty binary
manifest may then enter only `SharedImmutable` or the private heap-copy
transit. The historical empty-manifest attachment branch and Slice 4's focused
append-only installation are deleted. They never supplied a 5b
`RegionAttachment`, publication guard, attachment generation, or receipt.

The collector follow-on consumes that same shadow protocol for a nested
multi-root call fragment. It does not define parallel builder, attachment,
integration, ticket, or release states. Exact integration preserves cross-root
aliases and provenance, transfers the reachable manifest entries, and releases
them when the integrated receiver retires.

## PID directory and arrival lifecycle

A PID names one generational VM-local directory entry. Directory lookup
validates identity and yields delivery and route metadata, not mutable process
state. The abstract lifecycle is:

```text
Vacant -> Reserved(g, admission)
Reserved(g, admission) -> PendingSpawn(g, owner, epoch)
PendingSpawn(g, owner, epoch) -> Active(g, owner, epoch)
PendingSpawn(g, owner, epoch) | Active(g, owner, epoch)
  -> Moving(g, resident phase, source, destination, epoch + 1)
  -> PendingSpawn(g, destination, epoch + 1)
     | Active(g, destination, epoch + 1)
PendingSpawn(g, owner, epoch) -> Closing(g, terminal owner, epoch)
Active(g, owner, epoch) -> Closing(g, terminal owner, epoch)
Moving(g, resident phase, source, destination, epoch + 1)
  -> Closing(g, terminal owner, epoch + 1)
Closing(g, terminal owner, epoch) -> Dead(g) -> Vacant
Vacant -> Reserved(g', admission), where g' > g
```

`Reserved` is unpublished construction state and cannot admit arrivals.
`PendingSpawn` has a stable arrival cell and a seated resident lifecycle. A
BEAM child may still be awaiting task installation. A typed host child already
has one selected execution owner but keeps its body and runtime behind a closed
gate while sealed wiring completes. Pending work may stage and close, but no
partial or gated task may run. Owner activation publishes `Active` only after
the relevant installation contract is complete; failure uses the ordinary
close ledger. Fresh placement may move the complete pending resident; the
transfer retains its pending phase and cannot expose a partial task.

A host child request participates in this same lifecycle. Owner acceptance
revalidates any issuance-time requester generation before it creates the
private `Reserved` state. A typed construction capability can seat only that
exact generation and receives only an inert, one-owner runtime receiver. It
receives no `ProcessServices`, scheduler, process table, raw sender, or usable
runtime authority. Seating installs one declared execution owner and enters
`PendingSpawn`, commits any declared registered name, and keeps the execution
owner behind a closed body gate. Atom or name refusal and every later
pre-ready failure remove that exact name while closing the same generation.

After construction returns, one sealed runtime slot owns the exact cleanup
baton. Complete body-side wiring installs while the generation remains
pending. Owner activation publishes `Active` and returns an armed claim;
consuming the claim opens and wakes the exact body gate. A user-level
initialization acknowledgement may follow activation, so the cleanup baton can
span both `PendingSpawn` and gated `Active`; it is not a synonym for
pending-spawn state.

Cancellation before acceptance creates no slot. Error or panic before seating
rolls back `Reserved`. Error after seating, failed or timed-out initialization,
caller cancellation, receiver loss, dropped activation or ready claim, or an
unclaimed cleanup owner consumes the ordinary close ledger once.
Receiver loss remains a sticky slot terminal when it wins before the owner can
bind cleanup: later binding refuses installation, takes the one close baton,
and queues exact cleanup for the next owner drain. This is a prompt
cancellation terminal, not a cleanup-complete public initialization result.
If ready has already disarmed startup cleanup before the body takes its sealed
runtime, receiver loss clears that runtime and uses the normal
generation-bound body-loss terminal. It neither rearms the startup transaction
nor leaves a runtime-to-slot retention cycle.
Initialization, exact requested parent linkage, and result publication are one
fenced request transaction. The parent generation is captured at issuance,
validated before reservation, and consumed through the exact ready route.
Claim consumption after successful handoff moves cleanup into the ordinary
active lifecycle. No out-of-band started channel or second unrestricted
scheduler callback may leave an active child outside that accounting.

Scheduler-owned fibers represent the pre-ready completion fence as one
payload-free startup park. Ready publishes one exact-generation wake, while a
close destroys the suspended owner and permits only its terminal unwind
resume. The fiber does not poll a zero-duration timer, retry a desire during
destruction, or share this cold state with ordinary mailbox and timer parks.

The production process layer uses a nonzero `u64` directory generation and a
nonzero `u32` route epoch. Both terminalize before wrap. Directory generations
are VM-global and burned even when a private reservation rolls back, so a
reused local key receives a later generation rather than necessarily the next
integer. PID serial, wake generation, demand generation, and grant generation
also terminalize before wrap; their final concrete widths remain owned by their
respective layers. A stale PID, generation, or route epoch never authorizes
delivery or resident lookup. PID reuse cannot expose the previous entry's
staged work, wake state, process body, attachment, or external leases. When no
non-aliasing identity remains, allocation reports typed exhaustion rather than
wrapping or panicking. Source-erased visible PID fields carry neither the
directory generation nor the cell pin and therefore grant no lifecycle, route,
resident, or reuse authority.

A successful selected route lookup clones the existing `Arc<ArrivalCell>` as
its lookup pin. Opening selected ingress clones the lazily installed
`Arc<ArrivalIngress>` retained by that cell into the prepared publication and
its eventual notice or resident claim. Closing and PID reuse cannot reclaim or
repurpose the old cell while that handle or a reservation derived from it
exists. On
resident cleanup, `Dead` replaces the map's strong cell with an exact-generation
weak tombstone. The `+P` slot is released once after cleanup even when old pins
remain, while same-key reuse waits for the last pin to erase the tombstone.
Publishing and claiming `Closing` happens under the exact PID shard and cell
locks, but ingress sealing does not. The writer snapshots the installed
ingress, releases both directory locks, seals admission, then reacquires the
locks and revalidates the pinned generation, source phase, and claim. Posted
notices and resident claims separately drain or purpose-retire accepted work
outside those locks. This prevents an admitted NIF send whose trace re-enters
the same shard from forming a lock cycle with close. Route exhaustion follows
the same two-phase law and accepts only that exact `Closing` state or the same
generation already advanced to `Dead` by its cleanup owner. Admission revalidates
generation, close state, and the accepted route epoch at its linearization
point. The typed notice retains that pinned cell through owner classification,
so the selected route cannot cross a PID-reuse ABA boundary.

The current process-private movement precursor can change either visible phase
to `Moving` only after revalidating that exact pin. It refuses any installed
selected ingress under the same lifecycle lock, because movement does not yet
own a restamp and transfer fence. It carries the source phase through
destination publication, explicit source restoration, and abandoned precursor
drop. Abandonment restores the source and never releases admission; the
precursor is not exported as resident movement authority. Route-epoch
exhaustion instead closes ingress admission and enters `Closing` with the
honest source phase retained. A source-erased PID or copied route fields cannot
mint this precursor.

An `ArrivalCell` remains valid while a pending-spawn, active, or moving PID can
accept work. It contains only stable admission and routing state. The scheduler
holding the run lease owns the `ResidentBody`. Cross-owner delivery stages
through the arrival protocol. Same-owner delivery may use a scheduler-local
resident path after validating the current generation and epoch, subject to the
sender-target ordering law below.

During `Moving`, a sender may observe the source epoch, the destination epoch,
or an explicit transition state. Every allowed observation must either stage to
the stable cell or retry against a newer epoch. It cannot drop, duplicate, or
apply the entry directly to both residents. `Closing` rejects new user delivery
according to exact BEAM exit semantics while allowing the lifecycle protocol to
drain or discard already admitted work deterministically. When close races
migration, one transition wins the route epoch and names exactly one terminal
owner. Closing either aborts transfer before the source publishes handoff, or
completes takeover and closes on the destination. Only the terminal owner
drains or discards admitted entries. `Dead` cannot publish until reservations
accepted under earlier epochs are committed or classified and both sides have
acknowledged the transfer result. The losing transition retries against that
result or cancels before admission linearizes.

Resident cleanup includes destruction of all process-owned state. Exit, halt,
and VM teardown first close admission and remove the resident, then run those
destructors while the generation remains `Closing` and `+P` remains charged.
Only after cleanup completes, including contained unwind from a panicking
destructor, may the exact close owner publish `Dead` and release `+P`. The panic
may resume after that obligation is settled. This ordering prevents same-key
reuse from racing old process or resource destruction.

The former compatibility `MigratingProcess` handoff is deleted. It transferred
split process and task records and therefore cannot serve as the selected
resident-transfer authority. A future transfer packet must own the complete
resident and exact PID reservation as one armed transaction. Abandonment or a
pre-seat failure must claim and seal `Closing` before dropping the resident,
contain destructor unwind until `Dead` and `+P` settle, and resume a panic only
after that obligation is complete. Successful installation must finish all
fallible validation, storage, route, and timer preparation before an infallible
seat-and-publish tail disarms packet cleanup. No independently dropped
reservation may publish `Dead` ahead of its resident owner.

## Sender-target ordering and local arrival

BEAM preserves order when one sending entity sends several signals to one
destination entity. It does not define a global wall-clock order across
unrelated senders. A process, port, distribution or channel incarnation, host
effect lane, timer owner, and other ordered producer therefore carries an exact
source lane for the target generation it addresses.

Entries in one sender-target lane become observable in source order. Entries
from unrelated lanes may be staged, drained, or applied in either order unless
another BEAM rule creates a causal edge. Priority signals retain their separate
OTP semantics.

A current owner holding `RunLease` may admit an exact-generation local arrival
to the process's owner-local batch. That batch occupies the same arrival-owner
slot as a routed claim and is drained by the same resident `Action`; it need not
touch shared route or ingress state. A route or path change cannot let that
shortcut overtake an earlier effect from the same lane. Before a migrated
sender executes from a new owner, and before a
migrated target exposes a path-changing local shortcut, a consuming transfer
fence proves that causally prior work from each affected sender-target lane is
visible or terminally classified. The fence orders those lanes, not the whole
arrival cell.

Sender-keyed queues, source-frontier vectors, route-epoch barriers, and
equivalent algorithms remain candidates. Every implementation proves direct to
staged and staged to direct transitions, sender and target migration, close,
distribution-incarnation change, and PID reuse without imposing a universal
shared lookup or global drain on same-owner work.

If the target is already runnable, direct application cannot borrow it while
its queue-membership token remains published. The owner consumes or withdraws
that token, mints the target `RunLease`, mutates the resident, releases the
lease, and republishes exactly one token if it remains runnable. An exact
owner-local staging path may defer mutation until ordinary dequeue instead.
Whether withdrawal preserves queue position and which local staging structure
is used remain implementation choices.

## Substrate query lifecycle

The current `SubstrateQuery` variants have these exhaustive target contracts:

- `RustlerNifSend` is a sender-target ordered effect and `KillProcess` is a
  terminal target effect. They enter exact arrival admission and are applied
  under owner authority.
- `IsProcessAlive` observes exact directory lifecycle, while
  `CanonicalLocalPid` classifies VM identity even after a local PID is dead.
- `Whereis`, `Registered`, and `Nodes` read VM registry or topology services.
- `ProcessSummary` and `LargestProcessMemoryPart` inspect one exact resident
  generation under `RunLease` or a selected immutable resident snapshot.
- `BreakInfo`, `ProcessKillerList`, `ProcessListPart`, `SystemInfoPart`,
  `BreakInfoPart`, `Memory`, and `MemoryPart` are declared node-wide fanout or
  snapshot operations.

Each accepted query binds a non-wrapping query generation to one reply
terminal. Success, stale or dead target, cancellation, receiver drop,
scheduler close, and VM teardown consume it once. A targeted query enters its
exact `ArrivalCell`; it is not buffered for resident movement. Numeric
scheduler home is never query authority. Effect ordering uses the applicable
sender-target lane. Diagnostic
fanout declares a snapshot boundary, accounts for one contribution per owner,
and returns an explicit terminal result instead of a plausible partial view.

Stable lifecycle, identity, registry, and topology reads do not require a
resident lease. Resident summaries and memory contributions do. The production
replacement deletes raw `SubstrateQuery::process_target` routing,
`SubstrateQueryRouter`, and duplicate BEAM and native table-apply authority.
The query enum may remain a transport shape only when it no longer chooses
authority.

## Stage, wake, drain, and park protocol

Staged admission and notification use monotonic publication, not a Boolean wake
bit. The conceptual frontiers describe work availability and owner observation.
They may be scalar counters, per-lane vectors, or an equivalent proof and do not
impose observable order between unrelated sender-target lanes:

- `published`, the complete staged work visible to the owner;
- `observed`, the published work the owner has drained or classified;
- `notified`, the pending publication covered by a wake; and
- `owner_epoch`, the scheduler route generation that may consume the work.

The states derive from these values:

```text
Quiescent: observed covers published
Pending:   published contains work not covered by observed
Notified:  notified covers pending work for the current owner epoch
Draining:  the owner holds the run lease and advances observed
Moving:    the old owner publishes observed and transfers the epoch
Closed:    no new staged work may be admitted
```

The protocol obeys these ordering rules:

1. Admission has one linearization point at which the complete entry is visible
   and its committed publication frontier advances. If producers reserve
   positions out of order, the implementation maintains a contiguous committed
   frontier, per-lane committed frontiers, or an equivalent proof. An
   uncommitted reservation never appears in `published`, and an owner never
   classifies an uncommitted entry.
2. A producer notifies the current owner when its publication is not already
   covered by a notification. Redundant notifications may be coalesced.
3. Only the current owner drains entries and advances `observed`.
4. Before parking, the owner checks publication after advertising its intent to
   park. New work therefore observes either an active owner or a park state that
   it must notify.
5. Migration publishes the source observation point, consumes the applicable
   sender-target transfer fence, changes the owner epoch, and forces a
   destination notification whenever staged publication is not covered by the
   transferred observation frontier.
6. Close prevents new publication, accounts for every admitted reservation,
   and reaches `Closed` only after pending entries have their defined
   disposition.

An owner-local admission under an exact resident lease appends to the
process-owned arrival claim and publishes or coalesces one `Action`. It does
not enter these shared staged frontiers. The common guarded drain performs the
destination import and advances its local batch. Its path-change fence still
must reconcile causally prior same-lane work before movement is enabled.

The safe physical encoding is selected. The route mutex gates lifecycle and
lazy ingress installation. Once installed, one ingress-state mutex owns the
queue, admission state, accepted and observed frontiers, admitted NIF
reservations, begun owner batches, and wake state. A queued-count atomic may be
an optimistic hint only. Move-only wake claims and notices carry prompt
authority and cannot recover admission or resident access. The packed-atomic
wake challenger changes CPU by under two percent and is rejected because that
gain does not pay for its complexity.

Each queued notice owns the exact old-cell lifetime pin plus its route and wake
stamp. Movement holds the episode. Finish installs the destination route and
rearms the same wake generation under the route and ingress locks. The armed
claim then captures and posts one current-route replacement before eventual
resident and runnable publication. A stale stamp cannot target a fresh cell.

Transport shutdown first terminalizes every cell. While the VM retains the
sole strong transport root, it calls `NoticeTransport::shutdown()`. That call
returns typed batches, which the scheduler classifies after releasing every
lane lock. Only then does the VM drop the root. A terminal old-cell notice is
inert and drops only its exact pin. A live `Posted` notice cannot be discarded
as transport cleanup.

The selected production cut joins owner take, real mailbox fold, drain and
park, close and reuse, typed notice transport, and `ResidentStore` and
`RunLease` authority. The default runtime keeps its legacy producer and wake
behind the opposite feature boundary. A multi-scheduler admission publishes
its complete entry before the notice, then advances source activity before the
wake callback. The receiver revalidates the notice into one process-held claim
and `Action`. Retry restores the exact guarded front; fatal close and scheduler
shutdown drain or purpose-retire the accepted prefix outside locks. At N=1 the
same process-held claim owns an allocation-free local batch and no shared route
or ingress is installed.

Owner-granted movement and transfer remain open. The selected precursor refuses
an installed ingress rather than creating a second restamp or fence authority.
When movement is implemented, it must consume the existing arrival-owner and
route generations, preserve sender-target order, and leave no compatibility
producer or wake selector beside the selected path.

## Run lease, register publication, and migration

One scheduler-local `ResidentStore` owns the complete process lifecycle as one
exact stable slot and boxed-body cohort. That cohort holds one
queue-membership state and one exhaustive execution kind:

```text
PendingSpawn | Taskless | Beam | RustHost | Fiber
```

`PendingSpawn` owns post-seat construction authority: the moved `SpawnIntent`
for BEAM, or the exact host or fiber attachment plus its closed activation,
generation, and cleanup baton. `Beam` owns a lazy out-of-line real task. Its
task also owns async, bounded yielding, native-recursion, generated, and JIT
resume state. There is no generic native, parked-parent attachment, or
standalone-continuation arm. A later
standalone owner needs a real consumer and a fresh concrete root, yield,
terminal, generation, and density packet.

One selected direct ProcessBIF trap pairs the resident's `TrapFuture` with a
private interpreter continuation before the future enters the pending index.
That move-only, thread-bound holder retains only scalar call coordinates and
the exact executable-generation borrow; its argument words remain in the
parked interpreter's X prefix, so the holder contributes a typed zero to the
root inventory. A ready recipe publishes against the saved X0 and records one
Returned or Raised latch before the scheduler consumes the holder and queues
Runnable. Failed and Unattempted recipes consume the still-Awaiting holder.
Seat refusal and postpublication containment abort it before contained future
retirement. Trap-exit close retires the future and consumes its Returned latch;
fatal exit retires the future before teardown drops the holder, and other
teardown retires both authorities exactly once. The initial call charges and
dispatches once; resumption never invokes its BIF row.

Selected synchronous `erlang:yield/0` and self-GC use rootless ProcessBIF
effects instead of the trap pair. Settlement first publishes the fixed result,
then advances the ordinary continuation or arms deferred tail return. Self-GC
records its scalar request before returning the canonical yielded disposition;
`yield/0` returns a purpose-specific disposition that the run loop converts to
the same post-slot accounting, signal, GC, Runnable, and priority-tail requeue
boundary. Neither path can replay its BIF row after becoming runnable.

The process's logical `y_top` is not itself a physical-root boundary under the
arena collector, which conservatively visits the retained Y-stack allocation.
Only source-lowered `call_last` and `call_ext_last` carry exact provenance that
their adjacent `Deallocate` and tail transfer are one BEAM operation. The
interpreter nils that proven retired physical range before lowering `y_top`;
standalone deallocation retains its physical values because a catch edge may
restore them.

The selected local counters MagicRef vertical uses the resident stateless
holder, not the direct ProcessBIF trap holder. Each of its six rows charges and
invokes once. A term-building result or decided exception becomes one portable,
zero-execution-root once-terminal before destination settlement. Inventory
retry restores that exact terminal and skips callback, cost, literal install,
snapshot, and allocation construction. A mutator instead installs the exact
prebuilt `ok` terminal proof before its infallible private atomic operation;
the scheduler then publishes that word without fallible construction. Fatal
exit or teardown retires an unpublished MagicRef-bearing plan once;
cross-owner copy and collection keep the selected `0x84` descriptor's exact
reference shell and counters payload.

Each VM owns one private weak counters-recovery domain. Construction mints the
canonical reference shell before publishing its payload. ETF encoding saves an
idempotent association between that exact shell and live allocation, while
decode consults recovery without saving or minting. A live association restores
the same payload and mutable state; an expired, unknown, noncanonical, or
foreign identity remains an ordinary reference. The selected inbound codec
retains the recovered payload in its immutable retry recipe and creates the
sole destination MagicRef only after local admission.

An ordinary stateless or synchronous direct ProcessBIF ProcessRegion build
also carries any contained old-owner retirement incident past result or
exception settlement. The ordinary path reports only after its lexical
terminal is durable. The direct ProcessBIF path additionally commits an
already-prepared external effect or self-GC request before reporting. A
rootless `yield/0` effect has no retirement-bearing build or external carrier.
A post-build settlement failure reports the committed retirement while
preserving the same failure; no incident becomes Retry and no callback is
replayed. Direct-port builds retain the same incident through request arming
and host or monitor preparation. Success publishes the lexical terminal and
every prepared port or monitor effect before reporting. A post-build refusal
reports before returning the unchanged defined failure, so it cannot replay
the port call.

The cases are semantic, not a frozen Rust enum layout. Opaque or thread-affine
Rust-host and fiber payloads may stay in specialized attachment stores keyed by
exact VM, PID, directory, and attachment generation. Such an attachment can pin
the resident and block transfer or collection, but it cannot own another
lifecycle, mailbox, wake, queue membership, or close path. Fiber polling and
drop stay on the final permitted thread.

ADR 0045 makes active execution mode orthogonal to that durable payload
classification. A Rust host or fiber may publish and park its native parent
inside the resident while interpreter or generated BEAM becomes the only
active mode. The parked attachment is not another execution kind, resident,
mailbox, or lease. A representation must reject simultaneous active Rust and
BEAM continuations and must retain exactly one child completion terminal.

Before production combines `Process` and `Task`, it extracts
`ProcessServices` from the table, process-kernel, and scheduler aggregates.
These narrow service views let a leased resident use registries, timers,
resources, distribution, host effects, code, and topology without carrying
scheduler-wide state or turning a whole-table borrow into resident authority.
PID-targeted consequences still enter `ArrivalCell`.

Process-aware BIF and interpreter code already use the narrower current-state
precursor `ResidentOps`. It is an exclusive, call-scoped, thread-bound semantic
surface over the one current table implementation. It returns owned snapshots
instead of resident borrows and exposes no table, collection, timer wheel,
pending map, queue, home, route, or movement handle. Binding a current resident
validates the exact VM-local pid and local key, so visible wire equality cannot
mint self authority. The boxed-resident cut changes the owner that implements
these operations; it does not add a selector or parallel backend.

One scheduler at a time may mutate a `ResidentBody`. The lifecycle is:

```text
Resident -> Runnable -> Leased(owner, epoch) -> Quiescing -> Published
   ^                                                   |          |
   |                                                   |          +-> Moving
   +----------------------- Suspended <----------------+                 |
   +--------------------------------------------------------------------+
```

Acquiring a `RunLease` validates the PID generation, resident generation,
owner epoch, and queue membership. Acquisition consumes or withdraws the one
published queue-membership token when it exists; it does not merely observe a
separate queued state and then borrow the resident. The lease gives exclusive
access to the heap, stack, mailbox, execution state, and lifecycle fields.
Queue membership is represented once and cannot coexist with an active lease.
Release parks, closes, transfers, or republishes exactly one membership when
the resident remains runnable.

Before suspension, handoff, or migration, the owner reaches a statepoint and
publishes every live register, root, continuation, reduction charge, interrupt,
and side-effect phase required by the suspended format. Migration then moves or
rebinds only published state. The destination cannot execute until ingress and
wake ownership have transferred and the source lease is no longer usable.

Lease release alone is not quiescence. The owner consumes the lease through an
exhaustive transition that produces one move-only `ResidentQuiescence`
authority. It proves queue withdrawal, complete publication, no live native
activation, GC, inspection, or record borrow, and explicit absence or
classification of pinned attachments. A Boolean or reusable counter snapshot
cannot replace it. Local restoration, terminal close, or transfer consumes the
token exactly once.

Same-process nested execution consumes an explicit process-owned re-entry
record. A live native home uses the same protocol for ordinary MFA and fun
apply: it publishes an exact parent attachment and every root before the BEAM
child runs as that pid. Re-entry cannot acquire a competing lease, run another
BEAM process while unpublished cached roots remain live, or permit active Rust
and BEAM continuations to mutate one process concurrently. Cancellation cannot
resume the parent until the child reaches a declared terminal.

The tournament may store running registers in a scheduler-local bank, a small
process-inline bank with pooled overflow, or a dirty cache over one suspended
format. Liveness determines published words. No candidate may allocate or scan
the maximum register bank on every schedule boundary.

The completed shadow comparison retains the scheduler-local full bank plus
compact spill as a provisional capability leader, with the inline bank as the
low-X work counterfactual and the dirty cache as the memory-efficient
challenger. That result is not a production layout selection. Its denominator
is one source-ordered static visit per retained site, and backend-dataflow
roots, dynamic frequency, pool synchronization, and remote release remain
unavailable. Production work must first compare scheduler-local pooling with a
synchronized shared pool, prove run-lease and rewrite coherence, and exercise
exact roots under forced GC and every exit class. The evidence is in the
[running-register storage tournament](../perf/experiments/register-storage-tournament.md).

### Bounded owner-to-flight selection

ADR 0043 selects the logical consuming owner-grant and quiescence contract. The
safe shadow owner/run-transfer tournament closes the bounded authority seam
between the selected RA-3 owner grant and RA-4 boxed resident. It does not
change production process storage or migration. Grant phase, resident phase,
and exact resident-box location remain independent authorities. Their checked
matrix permits exactly one location at every recorded transition.

The packed grant and its smallest production authority substrate now live in
`dreamvm-resources`. Raw numeric transitions are private in ordinary builds.
The workspace-public boundary issues move-only VM, home,
destination-lifecycle, demand, offer, acceptance, flight, source-recovery, and
terminal-cleanup capabilities. No physical-owner capability exists in
`Accepted`. One consuming source operation first wins exact
`Accepted -> InFlight`, then exposes `FlightOwner`. If close wins, it returns
the accepted capability and source candidate unchanged without touching the
fixed recovery slot. `InFlight` alone is the slot-capacity proof. The successful
capability chain does not touch recovery synchronization, while exceptional
drop moves the owner into that exact destination slot without allocation.

This substrate deliberately stops before resident extraction or scheduler
wiring. A real queue or channel must establish the payload happens-before edge
when it moves `FlightOwner`; neither the relaxed packed cell nor its
notification can publish resident memory. The recovery-slot mutex establishes
that edge only for exceptional ownership. VM lifecycle close changes the exact
packed phase, then terminal cleanup takes the owner through the same slot. It
does not infer ownership from the lifecycle word. A separate topology-aligned
lifecycle handle lets close race destination completion without sharing the
non-`Sync` scheduler home. `NoFlightOutstanding` proves only grant-flight
quiescence. It may coexist with stale demand or accepted tokens, a
source-retained candidate, or an already-returned completed owner.

The RAII guarantee assumes trusted internal code runs destructors. Forgetting a
capability, aborting, or terminating the host can leak ownership and stall a
generation. Generic `T` also does not prove logical resident uniqueness. The
resident layer must supply a sealed exclusive payload before this boundary can
authorize a real process move. The home and lifecycle handle arrays are
bootstrap/table memory and remain inputs to the later density packet.

Ordinary execution borrows a scheduler-local resident through a non-cloneable,
thread-bound `RunLease<'a>`. The borrow excludes migration, process close, GC
or native activation takeover, and another record borrow. Transfer can extract
the box only after RA-6 publishes roots and a resumable effect phase, then
releases native activation and all borrows. The source consumes the resulting
`ResidentQuiescence`, accepted owner grant, applicable sender-target transfer
fence, and exact VM-domain, PID, directory, route, demand, and destination
lifecycle capability in one transition.

A later resident layer may use a source-local extraction guard before entering
the grant boundary, but the grant layer does not expose a guarded owner in
`Accepted`. Its single source operation consumes the accepted grant and sealed
candidate, wins `Accepted -> InFlight`, and returns `FlightOwner`; a losing
transition returns both inputs for source-local repair. Flight, outbound
envelope, real cross-scheduler channel payload, and installer are then
move-only locations for one box. Notification is only a poll hint. Destination
installation and rollback reconcile route and ingress authority before
publishing runnable work.

Scheduler endpoint loss reroutes an open movable process. Source loss permits a
valid destination install, destination loss rolls back to the source, and
losing both uses an explicit VM recovery owner. Only process close or VM
teardown disposes the resident. Grant failure or generation exhaustion disables
later migration without disabling local execution. Demand and route
generations terminalize before wrap.

A resident with a thread-affine host or fiber attachment never enters this
flight protocol. While its final thread remains live, route or control endpoint
loss can repair only its movable metadata. Before that thread exits, a
finalizer, unwind, or join guard closes admission, terminalizes the resident,
and polls, drops, or destroys the attachment on the permitted thread. Movable
directory, tombstone, and resident-core cleanup may transfer only after that
terminal. A generic recovery scheduler cannot operate or resurrect a pinned
attachment. Disappearance of the OS thread or host process without its
finalizer is a terminal VM or process failure, not an in-process recovery case.

RA-2 remains the only authority for fragments, manifests, binaries, resources,
and literal leases reachable from the resident. RA-6 remains the only authority
for native activation, statepoints, roots, and effect commitment. Moving the
resident neither clones those owners nor invents a second publication meaning.

Production adoption still requires one physical resident, an audited safe
thread-transfer boundary or an unsafe one feature-gated under ADR 0009,
move-only migration signals, bounded non-failing recovery, and reconciliation
of every real ingress and control frontier. The exact state matrix, counter
packet, Loom boundary, and deletion conditions are in the
[owner/run-transfer lease tournament](../perf/experiments/run-transfer-lease-tournament.md).

## Native statepoints and effect commitment

Native execution separates immutable reconstruction facts, hot running state,
and cold side-exit payloads:

- `StatepointDescriptor` records source instruction, its artifact-local
  definition and statepoint identity, logical values,
  provenance, representation, materialization recipes, synchronization mask,
  effect phase, reduction rule, possible actions, and exception reconstruction;
- `ExecutionState` borrows the resident body under its `RunLease` and caches
  register values plus heap, stack, reduction, interrupt, and code-context
  cursors needed on the hot path; it owns none of the underlying storage; and
- `NativeExitRecord` carries only the cold payload selected by a typed exit.

The descriptor never recovers a VM module generation. Runtime interpretation
joins its artifact-local identity to an exact `CodeBindingLease`. The code
server remains the sole generation-lifecycle and module/literal owner. The
service binding named by the lease borrows that exact generation capability
and leases its literal owner plus compatible text; it cannot become generation
authority.

Statepoint construction consumes one exhaustive semantic-facts authority. A
verifier must account for explicit and implicit register uses and writes,
caller-saved X and float-register invalidation, normal and exceptional handler
edges, calls, tail calls, suspension and resume edges, and exact function range
and source mapping. It derives each synchronization mask from logical liveness
and rejects compilation when an instruction or edge has no fact. Forced-GC and
poisoned-register tests then prove that omitting any required root or material
value fails before the metadata can authorize native execution.

The abstract transition is:

```text
Running
  -> StatepointPrepared
  -> RuntimeOperation(effect phase)
  -> Running | Yield | Suspend | Raise | Deopt | Stop
```

Each effectful operation advances through named phases:

```text
NotStarted -> Prepared -> Committed -> Resumed
```

An exit before `Committed` may retry from `NotStarted`. An exit after
`Committed` resumes after the effect or uses a continuation that cannot replay
it. No status value may leave the phase ambiguous. Reduction charging,
exception construction, tracing takeover, and interrupt observation follow the
same single-commit rule.

Helpers publish only fields named by the statepoint synchronization mask.
Inline tag tests, loads, word moves, guards, small arithmetic, and checked bump
allocation do not use a uniform indirect helper convention. Leaf helpers use
exact signatures. Allocation and suspension are statepoints. Effectful BIFs and
runtime operations return typed actions.

Explicit verified spills are the conservative control for the first integrated
proof because their roots can be enumerated without depending on backend stack
map behavior. This does not select them as the production layout. Stack maps,
fixed homes, and nonmoving trace maps enter the same tournament, and may replace
measured spill work only after forced-GC, exception, yield, deoptimization,
reload, and migration tests show complete roots and exact reconstruction. Rust
panics are caught before generated `extern "C"` boundaries, and unwinding
through generated frames is forbidden.

## Text artifacts and code bindings

Immutable native text and VM semantic binding have independent lifetimes. ADR
0042 and the focused
[native execution contract](native/native-execution-contract.md) own the exact
product and publication sequence.

`TextArtifact` follows:

```text
Building -> Validated -> Published -> Retiring -> Reclaimed
       \-> Rejected
```

Its identity includes source identity, exact closed execution product,
compiler schema, target, CPU features, and every VM-neutral code-affecting
option. It contains no VM-local generation, literal, import, export, resource,
dispatch, epoch, or process state. The first production store is bounded,
non-evicting, VM-local, and shared by that VM's schedulers. Host-wide sharing
is later work. Reaching the store's byte or entry cap causes compile bypass or
an explicit admission failure, not unbounded retention.

One `NativeCodeService` is rooted in the shared `Environment`. It owns the P3
bounded artifact store and P4 binding directory and closes new admission before
term-domain shutdown. Artifact keys remain VM-neutral and generation-neutral.
Identical current and old candidate bytes may share one artifact inside that
VM, while separate VMs retain separate stores, maps, and provenance. A raw-BEAM
request supplies canonical runtime identity plus conservative pre-build
mapped-byte and metadata-byte declarations. Placeholder identity and post-build
admission are invalid. A same-key construction join cannot block a scheduler;
an unavailable artifact falls back to the interpreter.

The current unreachable proof implements only that P3 artifact-store half.
The environment holds one move-only lower-layer owner and no parallel plan or
backend handle. Its private compact request has no production caller; a bounded
worker creates the exact persistent key, prepared build, maps, and sealed
artifact after conservative admission. The store uses fixed slots and
pre-reserved source and artifact indexes, then owns successful results by exact
artifact digest. Separate VMs retain separate stores and accounting scopes.
Consuming close detaches only inert typed terminal receipts, releases every
reservation, and leaves the service closing until every worker/product permit
retires. One synchronized VM-local coordinator makes concurrent shutdown
callers wait for that completion before term-domain close; unwind publishes the
completion before it resumes. No receipt retains service, store, artifact,
worker, reservation, or accounting authority.

The P3 ledger treats exact mapped and metadata extents as live with the sealed
product. P2 transient peak is separate historical evidence. Fixed slot-vector
payload bytes are exact, while receipt `Arc` allocations, hash-map buckets,
free-slot vectors, allocator rounding, and container overhead expose bounded
counts or capacities with typed-unavailable byte measurements. This is not a
claim of complete physical-memory conservation.

P3 grants immutable ownership and deduplication only. It has no entry address,
`BindingOpen`, publication, or invocation authority. The service mints a
non-cloneable one-shot `BindingOpen` only from an exact capability supplied by
the code server after its complete generation transaction. The code server
continues to own generation lifecycle and the exact module/literal owner; the
service cannot infer either from artifact identity or current lookup.

There are three exact execution eras. In the current pre-5b era,
`LegacyOwningAbi12` is the sole executable product and remains default-on in
the shipped CLI. Slice 5b deletes every legacy production admission and
invocation route, making all generated routes interpreter-only; the legacy tag
may remain only for stale-artifact rejection. After C1, the completed C3
resident cutover with production `RunLease`, and the minimum C5 statepoint
packet, ADR 0050 may open one narrow replacement through the service. It is
initially default-off, and every excluded route remains structurally
interpreter-only. Product equality is checked before one product's
`AbiHeader` provider-prefix support.

The code-server generation follows:

```text
Staged -> Current -> Old -> Purging -> Retired -> Reclaimed
          Current -> Purging -> Retired -> Reclaimed
```

The code server owns that lifecycle and the exact module/literal owner. A
service `CodeBinding` is keyed by the code server's capability and owns imports,
helper bindings, native dispatch context, epochs, and leases on that literal
owner plus compatible text. It does not own the generation or literal storage.
Local calls within old code remain in the exact old generation. External and
dynamic calls resolve through the VM-local current-export state. Cross-
artifact direct calls require a common lifetime lease or a stable trampoline.

A dormant local fun retains VM provenance and logical ErlFunEntry identity,
never an exact CodeServer generation record or `Arc<TextArtifact>`. It pins
neither a callable-generation execution lease nor a native binding lease.
Invocation checks current first, including identical-byte reload, and consults
old only when a distinct current does not own the logical identity. The chosen
CodeServer record then mints the exact callable-generation lease retained
through suspension. Interpreter and feature-off execution use only that lease.
Generated execution additionally asks the service for one `BindingOpen`,
minted only from the exact code-server capability when publication is needed.
Each active activation or suspended continuation owns its `CodeBindingLease`.
Artifact or store miss, native refusal, or abandoned publication falls back to
the interpreter without a partial native binding.

Raw source identity finds VM-neutral candidates but never identifies a module
generation. Each successful code-server load transaction creates a distinct
VM-local committed generation, even for identical bytes. Its durable
capability is available only after code-server commit and NIF bookkeeping,
dispatch registration, the module-generation increment, and the code-cache
epoch bump all succeed. The service directory stores separate current and old
bindings even when they lease the same text.

A later native publication asks the service to mint a non-cloneable
`BindingOpen` from one exact code-server capability for a callable current or
old generation. It is consumed once to publish one complete binding or
abandoned. Compilation and immutable text validation may run outside scheduler
locks; consumption revalidates VM, exact generation, binding table, lifecycle,
route, product, fingerprints, and concrete provider prefixes. A stale result
may retain compatible text but cannot publish over replacement or purge.

A native entry receives a VM-local binding context together with the
artifact-local definition or statepoint identity. The artifact identity alone
cannot recover a VM generation. The binding and active-frame leases remain
held across helper calls and typed exits until execution has either resumed
under the same binding or published complete suspended state. An exit record
cannot outlive the binding needed to interpret its descriptor.

Purge first has the code server prevent new callable entries and close the
generation capability. The service then closes the keyed binding and waits for
leases owned by active activations and suspended continuations to quiesce. A
dormant local-fun identity is not a lease and does not delay purge; a later
invocation observes the stale generation. Text can retire only after every
binding and activation or continuation lease is gone. A late compilation
result may enter a compatible artifact store, but it cannot publish over a
newer VM generation.

Absent, stale, inactive, unsupported, and pre-key-v2 artifacts use typed
non-native fallback without partial binding. Malformed or duplicate artifacts
claiming the exact current key-v2/manifest-v1 product fail catalog admission or
startup rather than silently falling back.

The durable publication ABI, private generated ABI, and effect-classed helper
ABIs are distinct. A stable AOT entry shape does not force every local generated
call to pay its context-delivery cost.

## Memory and work accounting

Every prototype reports physical work and retained memory before it can replace
production state. Counters are feature-gated, value-only observations whose
disabled path is shown to disappear or remain immaterial.

Every work packet fixes its logical-work denominator before execution. It names
the reset boundary, readiness boundary, terminal snapshot boundary, scheduler
and VM topology, and aggregation rule. Per-scheduler and per-VM counters sum
only after each owner stops, and the packet records conservation identities
such as attempts equaling classified outcomes. A counter without a fixed-work
denominator or reset boundary is diagnostic only and cannot select a candidate.

The minimum work packet includes:

- term copies, drops, allocated words, promoted words, traced words, and
  provenance classifications;
- fragment builds, copied words, attached bytes, integrated bytes, retained
  slack, manifest entries, and exactly-once releases;
- directory and resident lookups, route retries, epoch changes, stage outcomes,
  published entries, notifications, drains, empty wakes, and stranded-work
  assertions;
- run-lease acquisition, live and dirty register words, publication, migration
  bytes, first-turn cost, and remote access after migration;
- native direct operations, helper effects, statepoints, spills, exits, resumes,
  and reconstructed values; and
- compile jobs, queue and CPU time, text bytes, metadata bytes, duplicate source
  identities, bindings, active frames, and retained retired text.

The minimum memory packet separates live payload from resident, arrival,
directory, queue, timer, monitor, alias, register, heap, stack, mailbox,
fragment, allocator, native text, and native metadata bytes. It records
committed, reserved, active, retained, resident, peak, and post-peak shrink
where those concepts apply.

Process-density controls cover idle, sleeping, runnable, mailbox-bearing,
linked, monitored, native-resource, spawn-churn, and post-peak processes at
10K, 100K, and increasing counts up to the safe host limit. Shared artifacts
use proportional set size. Performance gains do not excuse a material loss of
lightweight-process density.

Each density workload fixes its ready and quiescent state, scheduler topology,
live heap and stack shape, mailbox depth and payload, links, monitors, timers,
resources, and coordinator overhead. The same committed BEAM input runs on
DREAM and pinned OTP. Each subject provides its own zero-worker and target
snapshot in one process. One adjacent DREAM/OTP block at a population is the
independent matched unit, and runtime order is balanced before sampling. Raw
samples, signed marginals, median, median absolute deviation, interquartile
range, and range are retained. Negative marginals are never clipped or removed.

PSS is the primary shared-memory measure, but each packet retains RSS, private,
anonymous, high-water, page-fault, status, and `smaps_rollup` sources needed to
explain it. Internal categories are mutually exclusive or explicitly marked as
shared or overlapping. Their sum is reconciled against allocator and OS totals,
with an unexplained residual reported rather than assigned to a convenient
bucket.

The host packet records kernel, page size, allocator, executable identity,
runtime flags, CPU topology, memory availability, and cgroup membership. It
resolves the controller mount and evaluates every visible ancestor using that
ancestor's own current usage and limit. Admission projects a conservative
observed or declared per-process slope. It refuses a run above a declared
absolute cap, fraction of current available memory, process-count cap, or
post-sample availability floor. Event counters, PSI totals, swap growth,
namespace visibility, the cap, and the stop rule are packet provenance, not
hidden harness defaults.

The maintained foundation packet is descriptive and cannot select a candidate
by itself. A later retain-or-reject campaign fixes its population, primary
metric, margin, matched-block target, maximum attempts, runtime order, and stop
rule before observing results. It uses an exact distribution-free order bound
on paired contrasts rather than treating median absolute deviation as a
confidence interval. Fewer than thirteen valid blocks cannot make a one-sided
95 percent median claim. Fourteen is the default retained target because it
balances runtime order; the eleventh sorted contrast is a one-sided upper
median bound with 97.13 percent achieved coverage, and the fourth is the
matching lower bound.

For a predeclared relative margin `m`, block `i` uses
`DREAM_i - (1 + m) * OTP_i`. Memory neutrality requires its upper median bound
to be at most zero and a separately bounded positive OTP marginal. A lower
bound above zero establishes a regression; anything between is inconclusive.
Ratios remain descriptive and are available only when both signed marginals
are positive. Invalid pressure or correctness blocks are retained with stable
reasons; statistically surprising but otherwise valid blocks are never
discarded. An inconclusive campaign starts a separately declared larger
campaign rather than appending observations opportunistically.

## Open tournaments and decision gates

The protocol is selected, but these physical choices and integration gates
remain open:

| Domain | Required candidates | Selection gate |
| --- | --- | --- |
| Term address | Tagged pointer, owner-relative offset, credible hybrid | Integrated projection, construction, provenance, GC, generated code, memory, and safe-backend packet |
| Collector | Generational moving, nonmoving page or Immix-like, bounded migration hybrid | Allocation, locality, fragments, native roots, Rust borrowing, peak memory, tail latency, and density |
| Public roots | Rewritable slots, borrow and freeze, call fragment, nonmoving borrow | Allocation and forced-GC safety, API coherence, root cost, re-entry, and no escape |
| Fragment placement | Retain attached, integrate on collection, eager copy, size and age hybrid | Send, receive, selective receive, escaped subterm, GC, drop, retained bytes, and tail work |
| PID directory | Current sharded map, sparse segments, and slab or radix variants that preserve the exact `Arc` pin and weak-tombstone law | No-ABA lifecycle, exhaustion, lookup and admission work, sparse memory, close, reuse, and density |
| Process residency | Scheduler-local boxed owner with local-map, sparse-index, pooled-allocation, and contract-preserving hot/cold variants | Short turns, migration, cross-NUMA first turn, remote frees, lookup count, and density |
| Ingress payload and production integration | Sender-keyed staging and batching over the selected route mutex plus lazy one-mutex ingress cohort | Sender-target FIFO, real fold and OTP effects, owner-batch panic, weak-tombstone reuse, close, migration, wake proof, staged work, cache traffic, and memory slope |
| Balancing | Owner-grant policy variants including no migration; direct lease claim as a counterfactual only | Fixed work, parallel gain, locality, fairness, residence, and transfer cost |
| Running registers | Scheduler bank, small inline plus overflow, dirty cache | Live and dirty words, roots, spill work, continuation cost, and density |
| Native roots | Explicit spills, stack maps, fixed homes, nonmoving trace maps | Forced GC, every exit class, register pressure, metadata, and generated work |
| Native calls | Bounded machine stack, flat continuation dispatch, hybrid | Calls, tail calls, stack growth, exceptions, tracing, reload, deopt, and GC |
| Baseline engine | Full Cranelift CFG, threaded or superinstruction executor, template baseline, linked AOT control | Cold compile, code size, first use, dynamic direct coverage, steady work, and startup |
| Interrupts | Atomic reason word, scheduler cache plus remote flags | Polling work, coalescing, ordering, clear and recheck, and takeover bound |
| Text scope | VM-local, shared baseline plus VM-specialized optimized, fully shared, linked AOT plus host JIT | One, two, and many VMs across compile count, PSS, startup, hot work, reload, purge, and shutdown |

A candidate stops when it adds a universal lookup, reference count, lock, or
allocation to a common term, process, send, call, or schedule path without
removing more measured work. It also stops when it cannot model a lifetime race,
materially harms process density, weakens Rust ownership, taxes one or two VMs
only for fleet mode, or creates a permanent dual representation.

A performance-neutral candidate can still win when it creates a simpler or
safer invariant required by a retained downstream design. Its consumer and
bridge-deletion condition must be named, and its performance and memory packet
must show no material regression.

## Ownership and integration order

Term representation, heap layout, collector policy, fragment layout, process
residency, scheduler policy, native action semantics, code binding, and VM
identity leases remain DREAM responsibilities. Generic data-only BEAM facts are
proved in DREAM first. They move into erly only when the extracted API is
coherent and has another real consumer.

One implementation owns each protocol at a time. Crates may expose views and
typed adapters, but they cannot create parallel generation, route, wake,
fragment, root, statepoint, or code-lifetime meanings. Temporary bridges are
narrow, measured, and deleted when their named migration gate closes.

The integration order follows the dependency chain:

1. Freeze protocols, counters, memory attribution, and compiler facts.
2. Select term addressing, collector, public root, and fragment contracts in
   shadow kernels.
3. Select ingress, wake, balancing, PID directory, and resident layouts while
   production storage remains available as a control.
4. Migrate common term families with verifier and forced-GC coverage.
5. Select running state, statepoints, baseline execution, native calls, and
   text scope in one integrated vertical.
6. Integrate the selected resident and execution paths, then delete duplicate
   keying, ownership, replay, and text mechanisms.
7. Revisit specialized maps, mailboxes, registries, and fleet scheduling only
   on the retained substrate.

Every selected production change updates the relevant ADR, crate scope, public
contract when user-visible, correctness matrix, performance packet, and memory
packet in the same functional chunk.
