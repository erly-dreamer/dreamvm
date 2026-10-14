# 0043: Join PID admission, resident, and transfer authority

Status: Accepted (clarified by ADRs 0045 and 0051; cutover governed by ADR
0048; planning clarified by ADR 0058)
Date: 2026-08-08

Amends: ADR 0014 (multi-scheduler ownership and migration) and ADR 0022
(delivery independent of scheduler placement).

Clarified by: ADR 0045 (Rust and BEAM execution share one process) and ADR
0051 (production-first resident and ingress sequencing).

Relates to: ADR 0033 (thread-affine fibers), ADR 0040 (identity provenance),
ADR 0041 (execution words and storage ownership), and the
[runtime authority protocols](../design/runtime-authority-protocols.md).

Production replacement follows ADRs 0048 and 0051. Inactive precursors may land
first. The resident, membership, attachment, lease, and owner-granted movement
authority may switch while `InboxProducer` remains the sole ingress. Its later
cut replaces that producer and routed prompt atomically with the selected
`ArrivalIngress`. Each switch leaves one owner for its boundary. Comparison and
rollback use separate revisions rather than a shadow resident or runtime
selector.

Planning amendment: [ADR 0058](0058-deliver-interop-and-performance-together.md)
preserves one pid, resident, mailbox, lifecycle, and execution owner. Interpreted
same-pid apply may precede movement and broad native execution. Current physical
lease and ingress forms remain controls, not permanent performance assumptions.

## Context

DREAM's current process lifecycle is split across a PID generator, process
admission counter, scheduler-local `ProcessTable`, interpreter task pool,
run-queue membership set, inbox directory, migration override, wake buffers,
native-owner registries, and subsystem-specific close paths. Those records are
kept coherent by scheduler convention. A table borrow can still mint mutable
process access without proving activation, close, inspection, or transfer
authority.

ADR 0014 correctly selected dedicated scheduler threads, scheduler-local
mutation, reduction-counted preemption, and owner-applied cross-thread work. Its
record-level migration amendment reflects the current split `Process` and
`Task` implementation, not the endpoint. ADR 0022 correctly separated delivery
addressing from scheduler placement and introduced a stable PID-addressable
producer. It then made a stronger claim than BEAM requires: every local delivery
must first drain one global staged stream.

BEAM's ordering law is per sending entity and destination entity. If one sender
sends two signals to one target in that order, the second cannot arrive before
the first. BEAM does not impose a global wall-clock order between unrelated
senders. OTP uses sender-keyed signal-queue buffers for this reason. Preserving
one global arrival stream would add shared work to same-owner delivery without
providing an observable guarantee.

The architecture ceiling-removal program therefore needs one contract that
joins PID admission, stable arrival, scheduler-local residency, exclusive
execution, wake and park, close, and owner-granted movement. The contract must
cover pending spawn and every current execution shape, not only ordinary
interpreter tasks. It also must keep directory packing, queue algorithms,
resident field layout, and scheduling policy open to measurement.

This decision closes the authority contract and selects the measured physical
resident store and lease recovery law. It makes no production implementation
claim and changes no runtime behavior.

## Decision

### One admission transaction and one PID lifecycle

One VM-local directory transaction owns PID allocation, process-limit
admission, directory generation, stable arrival publication, initial resident
installation, and rollback. A PID cannot become visible through a spawn reply,
name, live-set entry, relationship, or runnable token before its exact
generation has both a stable `ArrivalCell` and one seated resident owner.

The logical lifecycle is:

```text
Vacant(g)
  -> Reserved(g, admission)
  -> PendingSpawn(g, owner, route)
  -> Active(g, owner, route)

PendingSpawn(g, owner, route) | Active(g, owner, route)
  -> Moving(g, resident phase, source, destination, route + 1)
  -> PendingSpawn(g, destination, route + 1)
     | Active(g, destination, route + 1)

PendingSpawn | Active | Moving
  -> Closing(g, terminal owner, route)
  -> Dead(g)
  -> Vacant(g + 1)
```

`Reserved` is private construction state. It publishes no PID and accepts no
arrival. `PendingSpawn` is a published process whose lifecycle record and
arrival cell exist but whose execution variant has not finished installation.
It may accept messages, signals, relationships, cancellation, and close. Those
effects remain admitted against the exact generation. They do not run a partial
task. Successful installation atomically selects the resident execution variant
and makes the process eligible for ordinary wake and runnable publication.
Failure enters the same close transaction as any other process and classifies
already accepted work exactly once. Fresh placement may transfer the complete
pending resident, but never a half-installed task; `Moving` retains whether the
destination must resume `PendingSpawn` or `Active`.

PID serial, directory generation, route generation, wake generation, demand
generation, and grant generation never wrap into an earlier authority. A slot
whose next generation is not representable terminalizes. The allocator may use
another vacant identity; if none is representable, spawn fails through the
operation's typed OTP-compatible exhaustion result rather than reusing an old
identity or panicking.

`Dead -> Vacant` waits for every pinned lookup, admitted reservation, staged
entry, reply route, timer or external completion, owner-grant capability,
flight or recovery owner, and thread-affine attachment that can still name the
old generation. Reuse cannot expose old work, wake state, resident memory, or
external ownership to the new process.

The directory's segment size, shard count, key packing, generation widths,
atomic representation, reclamation scheme, and stable-handle representation
remain implementation choices. They must preserve these lifecycle and no-ABA
laws and must not tax the one-scheduler local path with unnecessary shared
access.

### One stable arrival authority

`ArrivalCell` is the only cross-thread admission authority for one published
PID generation. A pinned handle or reservation covers the complete admission
attempt. The cell owns:

- exact VM, PID, and directory identity;
- lifecycle admission state;
- current route generation and owner publication;
- accepted-work and owner-observation frontiers;
- wake publication for the current owner generation; and
- the lifetime pins needed to prevent close or reuse from racing an accepted
  entry.

It does not expose, retain, or reconstruct mutable resident state. A route,
scheduler index, cached local key, producer handle, wake token, or liveness
snapshot cannot substitute for arrival admission or resident authority.

The safe physical encoding is candidate A from the
[ArrivalIngress physical choice](../perf/runs/arrival-ingress-choice-2026-08-11.md).
The route mutex gates lifecycle and lazy ingress installation. The lazy
ingress's one state mutex owns admission, the staged queue, accepted and
observed frontiers, wake state, admitted NIF reservations, and begun owner
batches. Its queued-count atomic is an optimistic hint only. A move-only
`WakeClaim` and queued move-only `WakeNotice` are prompts, not accepted payload
owners. Close waits admitted NIF reservations and begun owner batches, but it
may terminalize accepted queued work without waiting a stalled prompt.
Candidate B's packed wake word is rejected because it does not clear the two-
percent performance threshold and provides no requested-byte density benefit.

The ordinary current-owner N=1 path still bypasses `ArrivalCell` and shared
wake state after validating the exact target under resident authority. The
multi-scheduler ingress allocation remains lazy. Once external ingress installs
it, park, movement, close, and transfer reconcile the same cohort. This physical
selection does not implement production `ArrivalIngress`. Real mailbox fold
and OTP signal semantics, owner-batch panic recovery, PID-directory weak-
tombstone integration, generation exhaustion, and the join to the production
`ResidentStore` remain cutover proof obligations.

Each queued `WakeNotice` owns the exact old-cell lifetime pin and its route and
wake stamp. Movement holds the episode. Finish installs the destination route
and rearms the same wake generation under the route and ingress locks. The
armed claim then captures and posts one current-route replacement before the
eventual resident and runnable publication. An old stamp can act only on its
pinned old cell and never target a fresh generation.

Transport shutdown first terminalizes every cell. While the VM still retains
the sole strong transport root, it calls `NoticeTransport::shutdown()`. That call
returns typed notice batches, which the scheduler classifies outside lane
locks. Only then may the VM drop the root. A notice for a terminal old cell is
inert and releases only its own pin. A live `Posted` notice is never silently
dropped. These are selected physical laws whose production join remains open.

Cross-owner and off-thread producers reserve, publish a complete owned entry,
and then notify. Publication is the work authority; notification is a
coalescible prompt. A stale route either stages into the stable cell or retries
against the newer route. It never applies an entry to two residents, drops an
accepted entry, or forwards by treating a scheduler home as process identity.

### Ordering is per sender-target pair

The observable ordering unit is one sending entity and one target generation.
A process, port, distribution connection or channel incarnation, host-effect
lane, timer owner, and other signal-producing authority each supplies an exact
source lane when BEAM ordering relates its effects. Two effects in one lane are
admitted and observed in source order. Unrelated lanes have no global
wall-clock order.

A current owner holding the target's `RunLease` may append an owner-local
arrival directly to the resident mailbox or control state after validating the
exact generation and route. It does not need to drain remote staging from
unrelated senders. If the target is already runnable and therefore owns the one
queue-membership token, the owner must first consume or withdraw that token,
mint the lease, apply the arrival, release the lease, and republish exactly one
queue-membership token. The owner may instead stage into an exact owner-local
lane and let ordinary dequeue consume the token. Mutating a resident while it
remains queued is forbidden. Queue-position preservation and the exact local
staging mechanism remain measured implementation choices. This direct path may
use no shared line in the ordinary one-scheduler case.

A path or ownership transition cannot let a later effect overtake an earlier
effect from the same sender-target lane. Before a migrated sender can execute
from a new owner, and before a migrated target can admit a path-changing direct
arrival, a consuming transfer fence accounts for the causally prior work that
could have used the old path. The destination proves that each such earlier
effect is visible or terminally classified before it permits a later effect in
that lane to become observable. This fence does not order or drain unrelated
sender lanes.

Sender-keyed staging, source-frontier vectors, route-epoch barriers, and other
equivalent mechanisms remain open. A candidate must prove the per-lane law
across sender movement, target movement, direct-to-staged and staged-to-direct
changes, distribution incarnation changes, close, and PID reuse. It must not
claim FIFO merely from queue insertion order across concurrent unrelated
senders.

### One scheduler-local resident

One scheduler-local `ResidentStore` owns the complete resident lifecycle. One
exact slot and boxed-body cohort contains one `Process`, one queue-membership
authority, and exactly one execution-kind state. Neither half is independently
owned, movable, reusable, or leasable:

- `PendingSpawn`, carrying one moved `SpawnIntent` or an exact host or fiber
  attachment plus its closed activation, generation, and cleanup baton before
  the declared execution owner becomes active;
- `Taskless`, for a lifecycle-only process with no execution payload;
- `Beam`, carrying a lazy out-of-line real scheduler task with interpreter,
  async, yielding, native-recursion, or later admitted generated execution
  state, plus at most its exact parked Rust-host or fiber parent attachment;
- `RustHost`, referencing one opaque host attachment; or
- `Fiber`, referencing one stackful fiber attachment.

These names freeze exhaustive semantic cases. ADR 0045 selects their logical
active-mode matrix and requires the BEAM execution payload to remain out of
line. Further hot and cold field splits, size classes, and placement of movable
native payloads remain measured implementation choices. No variant may own a
second PID lifecycle, mailbox, ingress cell, status, close path, or queue
membership.

There is no generic `Native` resident kind and no standalone native
continuation arm. Current generated and JIT continuations remain part of the
real BEAM task. A future standalone owner requires a current concrete consumer
and a fresh amendment selecting its owned representation, roots, yield, drop,
terminal, generation, and density laws. It cannot enter the exhaustive matrix
as a dead enum arm, generic payload, or dynamic surrogate.

### The physical store is one stable indexed arena

The selected scheduler-local store uses one identity index and one stable
slot-id arena:

```text
HashMap<ResidentKey, SlotId>

Vec<ResidentSlot {
    key: ResidentKey,
    slot_generation,
    body: Option<Box<ResidentBody>>,
    membership,
    prev: SlotId,
    next: SlotId,
    free_next: SlotId,
}>
```

`ResidentKey(u64)` is a private scheduler-owned packed `(id, serial)`
coordinate, not the public cached `dreamvm-process::LocalPidKey`. The store retains one
`VmIdentityDomain` and derives a `ResidentKey` only after that domain accepts
the complete pid. The coordinate has an identity hash and is useful only
inside that exact store. It grants no resident, lifecycle, flight, or exported
numeric authority. Directory, route, resident, slot, lease, and attachment
generations remain separate typed checks.

The `Vec` may relocate its slots, but queue links use stable `SlotId` values and
the complete `ResidentBody` remains at one boxed address. A slot generation
prevents reuse from validating an old slot identity. The identity map resolves
PID-targeted work; dequeue and queue relink proceed directly by slot id without
rehashing the resident PID. The membership union is exhaustive over parked,
queued, leased, closing, vacant, and `RecoveryPending`. No parallel queue token,
boolean membership mirror, or resident selector survives the production
switch.

This choice is safe Rust. A matched 10K and 100K topology measurement used a
1,392-byte representative of the old inline `Process` plus `Task` cohort and
found lower loop time for dequeue and release, keyed withdraw and exact
restore, cross-priority relink, and close and reuse. That representative is not
the size of the selected lazy, out-of-line production `ResidentBody`. The
direct 100K construction observed about 13 bytes more RSS per resident, while
growth from 10K to 100K left arena capacity at 160K. Production must therefore
select and measure exact reservation, bounded chunking, cold shrink, or
another explicit growth policy. The direct-construction RSS result is not a
global density bound.

ADR 0045 distinguishes durable resident payload from active execution mode. A
`RustHost` or `Fiber` process may park its native parent attachment while BEAM
becomes the active mode of that same resident. The parked parent is not a
second resident kind, lifecycle, mailbox, runnable token, or `RunLease`.
Exactly one Rust, interpreter, or generated continuation is active. The
physical representation may use a transition, nested state, or another
exhaustive union, but it cannot make active Rust and BEAM ownership coexist.

Opaque or thread-affine host and fiber payloads may remain in specialized
scheduler-local attachment stores. The resident holds an exact VM, PID,
directory-generation, and attachment-generation association. The attachment
can block transfer, inspection, or collection when its contract requires it.
Its presence never grants resident mutation. Fiber polling and destruction
remain on the final permitted thread. Process close or VM teardown consumes the
one attachment association and its terminal action exactly once.

A resident with a pinned attachment is a valid C3 resident. It declines owner
grants until the attachment becomes movable or reaches its own terminal state.
Core convergence does not require inventing an unsafe transfer for a
thread-affine payload. Later work may improve attachment mobility only with a
new safety and performance packet.

### Extract process services before changing storage

Before the production resident flip, scheduler composition extracts a
`ProcessServices` boundary from the current `ProcessTable`, `ProcessKernel`,
and `Scheduler` aggregates. It supplies narrow VM and scheduler services needed
while an exact resident operation is in progress, including registry, timer,
resource, distribution, host-effect, code, and topology views.

`ProcessServices` does not own residents, arrival cells, queue membership,
mutable lifecycle, or transfer authority. A service may resolve a name, manage
its own resource, or emit an exact PID-targeted effect, but the effect still
enters `ArrivalCell` and resident mutation still requires `RunLease`. The
boundary removes whole-table access as an implicit capability and lets the
resident owner move without carrying scheduler-wide services with it.

The extraction lands before `Process` and `Task` are combined. It must preserve
current behavior while replacing table-wide mutation escapes with the narrow
operations needed by spawn, signal drain, timers, registries, inspection, GC,
close, and teardown. A temporary adapter may be used within that migration
series, but it cannot survive as a second resident or lifecycle authority.

### Physical storage and semantic operations meet at one layer boundary

`dreamvm-sched`, layer 7, owns the concrete `ResidentStore`, `ResidentSlot`,
`ResidentBody`, queue membership, execution union, `RunLease`, and
`ResidentQuiescence`. Only that layer may compose the layer-6 `Process` with
the layer-7 task, run lane, native host, and fiber attachment. No lower crate
may name the store, slot, membership, or lease layout.

`dreamvm-process`, layer 6, retains the concrete process-aware BIF and runtime
semantic facade named `ResidentOps<'scope>`. It owns a private operation table
and exposes only semantic effects and owned observations. Its sole cross-crate
construction surface is a safe, doc-hidden higher-ranked callback constructor.
The caller supplies stack-borrowed semantic callbacks, and the constructor
runs a continuation with `&mut ResidentOps` for that fresh scope. At a running
slot, scheduler composition supplies those callbacks from one scoped
`&mut RunLease`. The higher-ranked scope prevents the facade, callbacks, or
lease-derived references from escaping. This uses no public backend trait,
selector, unsafe erased pointer, or per-call allocation.

The current `ProcessTable` bind and private operation table population are a
migration adapter. The production store switch deletes that adapter and all
production table binds in the same direct cut, rather than selecting between
backends.

The scheduler-facing `DriveRustProcess::drive` signature already receives
concrete `&mut ResidentOps`. The current scheduler binds that capability to its
sole table backend once per native-host drive; the host can atomically consume
one message and its exact three-state trace token but cannot retain or
reconstruct the table. The low-level `RustProcessHost` table adapters remain
only for bare-table composition and bind the same semantic capability
internally. At the store switch, the lease-scoped constructor replaces the
table bind without changing the host contract.

The unsafe-JIT `FastResumeProbe` currently raw-reads `Pool::in_queue` and the
native-host registry while a running slot holds disjoint mutable borrows. Those
facts join `ResidentStore` and cannot be read beside its exclusive lease. The
same switch moves current membership and exact attachment-quiet facts into the
lease-owned `ProcessBifCtx` check, deletes the raw queue and host projections,
and narrows any retained scheduler probe to disjoint I/O and immutable
environment facts. The switch adds no unsafe exception.

### Host child construction is typed and consuming

Host-side child creation uses the same admission and resident lifecycle as a
BEAM spawn. A queued request is a VM-bound, one-shot request capability. It
retains the exact requester generation at issuance when the child requests a
ready link. Owner acceptance revalidates that generation before reserving a
PID or running user construction. A cancelled request therefore creates no
slot.

The construction callback receives one `ChildAdmission` and an inert,
single-owner runtime receiver. It receives no `ProcessServices`, scheduler,
process table, registry, raw sender, sibling-spawn capability, runtime effect,
or attachment authority. It may seat exactly one declared execution kind. The
seat enters `PendingSpawn` with a closed body gate, and the callback returns
only an inert identity token.

After the callback returns successfully, the accepted reply binds one central
cleanup baton into the sealed runtime slot. The receiver installs the complete
body-side runtime while the exact generation is still `PendingSpawn`. A second
owner transaction revalidates the installed body, publishes `Active`, and
returns an armed activation claim. Consuming that claim opens and wakes the
exact body gate. Before that consumption, neither the body nor any runtime,
effect, query, resource, or sibling-spawn capability is usable.

The central baton spans `PendingSpawn` and an already `Active` but gated child
while the host completes initialization and delivers the spawn result.
Factory error or panic rolls back admission. Failure after seating,
initialization failure or timeout, caller cancellation, dropped buffered
claims, receiver loss, and teardown all select one exact close terminal.
Claiming readiness transfers cleanup to the ordinary active lifecycle. No
receipt, receiver, installer, or body edge can reap the same generation twice.

A scheduler-owned fiber that finishes initialization before the caller accepts
the ready claim yields one construction-only startup desire. The owner resumes
that park only for the exact PID generation after Ready wins. Closing instead
destroys the parked owner; the coroutine's terminal resume must return without
recording another desire. This fence neither borrows timer machinery nor adds
a steady-state fiber poll.

Initialization readiness, exact parent linking, and result publication are
ordered parts of the same request transaction. The ready terminal consumes the
issuance-time requester observation, stages the link through that exact
generation, commits the child half, and only then produces an armed ready
claim. Buffering a claim is not caller acceptance. Claim drop closes the exact
child; claim consumption in the poll that returns the PID commits success.
There is no forgeable delivery callback or out-of-band started channel.

Resident runtime effects retain the exact subject PID and directory generation
through the owner queue and revalidate before mutation. A stale effect cannot
act on a wire-equal replacement. The typed transaction replaces
`SpawnChildFactory`, the parallel BEAM and native child drains, direct
supervisor seating, unrestricted scheduler callbacks, and the independent
lease and reap bridges.

### Substrate queries are exhaustive typed operations

The current `SubstrateQuery` surface is exhaustively classified as follows:

- `RustlerNifSend` is an ordered effect from its exact caller lane to the exact
  target generation. `KillProcess` is an exact target terminal effect. Both use
  arrival admission and owner-applied mutation, not a table read disguised as
  a query.
- `IsProcessAlive` is an exact lifecycle observation. `CanonicalLocalPid` is a
  VM identity classification and remains meaningful for a dead local PID.
  Neither grants a resident lease.
- `Whereis`, `Registered`, and `Nodes` are VM-service or registry reads.
- `ProcessSummary` and `LargestProcessMemoryPart` inspect one exact resident
  generation under `RunLease` or an explicitly selected immutable snapshot.
- `BreakInfo`, `ProcessKillerList`, `ProcessListPart`, `SystemInfoPart`,
  `BreakInfoPart`, `Memory`, and `MemoryPart` are node-wide snapshot or fanout
  operations. Their protocol accounts for one contribution from every
  participating owner and never returns a plausible partial node view.

Every accepted operation carries an exact query generation and one reply
terminal. Success, stale or dead target, cancellation, receiver drop,
scheduler close, and VM teardown each consume that terminal exactly once. A
PID-targeted operation which races movement is admitted against the stable
arrival cell or buffered by exact PID, directory generation, and route
generation. A numeric home and later forwarding cannot substitute for that
identity. Resident reads take an inspection lease; stable directory and VM
service reads do not invent one.

Effects which BEAM orders use the same sender-target lane and transfer fence as
messages and controls. Diagnostic fanout declares its snapshot boundary and
quiescence semantics instead of inheriting incidental drain order. Once this
contract is integrated, `SubstrateQuery::process_target`,
`SubstrateQueryRouter`, `pending_migration_queries`, and the duplicate BEAM and
native table-apply paths are deleted or reduced to transport with no routing or
resident authority.

### `RunLease` is the sole mutable resident authority

Only the resident's current scheduler owner can mint a non-cloneable,
thread-bound `RunLease`. Acquisition validates VM and PID generation, resident
generation, route generation, lifecycle, and the single queue-membership
state. Minting the lease consumes or withdraws that one membership when it
exists; it does not merely check a separately queued process and then borrow
it. Active queue membership and an active lease cannot coexist. Lease release
either parks, closes, transfers, or republishes exactly one membership when the
resident remains runnable.

Physically, `RunLease<'store>` owns `Option<Box<ResidentBody>>` extracted from
the exact slot and retains an exclusive `&'store mut ResidentStore`. It borrows
neither a hash-map entry nor an arena slot across dispatch. Mid-slot insertion,
rehash, spawn, target withdrawal, link effects, and relink therefore proceed
only through methods on the lease's whole-store borrow. The lease is
non-cloneable and `!Send`; no execution future or thread may outlive that
scheduler-thread borrow.

Every consuming disposition prevalidates the slot, resident and lease
generations, membership, neighbors, exhaustion, and any fallible allocation
while the body remains armed. It then takes the body into an infallible commit
tail. `Drop` of an armed lease restores the body allocation-free to the exact
leased slot as `RecoveryPending` without publishing queue membership. The
owner must consume that state into one restore or close before minting another
lease. Normal disposition disarms `Drop`. This law covers a panic caught around
dispatch and an abnormal unwind which destroys the lease itself without losing
or publishing the resident twice.

The physical prototype proves candidate-specific store and lease generations,
not production acquisition. The switch must additionally validate the exact
VM, PID, directory generation, route generation, lifecycle, and resident
generation before extraction, and preserve those checks through every
disposition.

The lease is required for interpreter and native activation, mailbox and signal
drain, yielding BIF state changes, GC and root enumeration, lifecycle-sensitive
inspection, status and priority changes, close preparation, and transfer
quiescence. Stable directory or already published diagnostic snapshots may be
read without it only when they cannot access mutable resident state.

Suspension, yield, park, close, or transfer publishes every live execution word,
root, continuation, reduction charge, interrupt, side-effect phase, completion
recipe, and exact code and storage lease required to resume or retire the
process. No cached native state or borrowed resident field survives lease
release.

Releasing a borrow is not transfer proof. The owner consumes its lease through
an exhaustive quiescence transition that produces one move-only
`ResidentQuiescence` authority. That authority proves queue withdrawal,
published roots and execution state, no live activation, GC, inspection or
record borrow, and either absence or explicit classification of pinned
attachments. A Boolean, counter snapshot, or reusable marker cannot substitute
for it. The token is consumed exactly once by local restoration, transfer, or
terminal close.

### Wake, park, and close consume the joined authority

Remote and off-thread work follows `reserve -> publish -> notify`. Only the
current owner under resident authority changes process status or queue
membership. Redundant notifications may coalesce and a notification may be
empty, but neither condition can erase accepted work.

Before parking, the owner drains or classifies the work it has observed,
publishes park intent, and rechecks the accepted-work frontier. Work racing the
transition therefore observes an active owner or a park intent it must notify.
The process parks only when the recheck proves no unobserved accepted work for
that owner generation. A later owner installation performs the equivalent
reconciliation before runnable publication.

Close is one consuming terminal transaction, mutually exclusive with a live
`RunLease` and resident flight. It:

1. closes new admission for the exact PID generation;
2. waits for or classifies every reservation accepted before closure;
3. removes the one queue-membership state and prevents later runnable
   publication;
4. drains or retires accepted messages, signals, controls, timers, replies, and
   completions according to their BEAM semantics;
5. consumes links, monitors, names, aliases, ports, ETS, sockets, resources,
   traps, native state, host and fiber attachments, and admission ownership
   exactly once; and
6. publishes `Dead` only after no old-generation authority can act.

Construction failure, ordinary exit, fatal signal, host failure, scheduler
recovery, VM halt, and teardown use this same ledger. Scheduler endpoint loss
does not imply process death.

### Transfer is owner-granted and consuming

`DemandCell` is advisory. It may prompt owners and coalesce demand, but it does
not select, remove, borrow, or move a resident. A thief never pops a resident or
queue token and asks the owner to repair the result.

The source owner selects an eligible resident and offers an exact demand and
grant generation. The destination accepts once. The source then consumes all
of the following in one transition:

- the accepted owner grant;
- the local resident owner;
- the `ResidentQuiescence` authority;
- the transfer fence for causally prior sender-target work; and
- exact VM, PID, directory, route, demand, grant, and destination-lifecycle
  capabilities.

Success for a movable resident produces one move-only `FlightOwner` which
carries the resident and the source-established transfer-fence proof. The
resident can then exist only in the source extraction guard, outbound envelope,
channel, destination installer, bounded recovery owner, destination slot, or
terminal cleanup owner. Destination installation validates the complete
identity, binds the new route, reconciles accepted ingress and wake state,
consumes the carried fence proof, and only then publishes one queue-membership
state.

Pre-flight cancellation leaves the resident at the source. Source loss permits
a valid destination install. Destination loss restores a live source when
possible. Loss of both endpoints moves a movable resident to a VM-owned bounded
recovery scheduler. Only process close or VM teardown may dispose it. Recovery
cannot depend on allocation or a fallible operation from `Drop`.

A resident with a thread-affine attachment never enters `FlightOwner`. Loss of
its route or another recoverable scheduler endpoint may repair movable routing
state while the final thread remains alive, but loss of that final OS thread is
not an ordinary flight failure. Before the thread exits, its owner closes
admission for the affected generation, terminalizes the resident, and polls,
drops, or destroys the attachment on that permitted thread through a finalizer,
unwind, or join guard. Only after the attachment is terminal may movable
directory, tombstone, and resident-core cleanup transfer elsewhere. A generic
recovery scheduler cannot poll, drop, destroy, or resurrect the pinned payload.
If the OS thread or host process disappears without running the finalizer, the
VM or host process is terminal; this protocol makes no in-process recovery
claim.

Fresh placement, idle pull, proactive push, and offline evacuation use the same
owner-grant and flight protocol. Placement and balancing policy remain
replaceable. Pinned residents decline transfer without weakening local
execution or lifecycle service.

## Core cutoff and later work

This decision closes C0's process contract. C3 reaches its architectural
convergence point only when every frontier in the process ingress and control
inventory consumes these authorities and the old split owners, unrestricted
child factories, raw query routing, table-wide mutation escapes, stale-home
delivery authority, thief-selected removal, duplicate wake meanings, and
partial close paths are deleted. At that point later layout and policy work can
proceed as a side arc without preserving an authority bridge that limits it.

The core includes the complete host child request, initialization, reply, and
cleanup transaction; exhaustive substrate-query handling; pending spawn,
taskless processes, real BEAM tasks and their continuation state, Rust hosts,
fibers, pinned attachments, every existing ingress and control producer, all
eligible transfer directions, close, recovery, and VM teardown.
Correctness, one-owner conservation, fault injection, Loom, process-density
evidence, local-path counters, and fresh ADR 0009 review for any remaining
unsafe transfer are core gates.

The following remain later optimization or policy work and do not preserve a
core bridge:

- physical directory segmentation, sharding, packing, and reclamation tuning;
- sender-lane and staged-payload queue algorithms, batching, and production
  notification-transport integration over the selected mutex cohort;
- resident hot and cold splits, variant packing, attachment representation,
  and mailbox placement or indexing;
- attachment mobility beyond the safe pinned baseline;
- pull, push, fresh-placement, locality, NUMA, and no-migration policy choices;
- compact registries and further lightweight-process density work; and
- many-VM fleet policy and host-wide sharing.

Changing one of those choices does not require another ADR when it preserves
this authority and ordering contract and passes its evidence gate. A change
that introduces a second lifecycle, shared mutable resident access, reusable
quiescence proof, global ordering tax, or thief-selected movement does.

## Consequences

- Dedicated scheduler threads, scheduler-local mutation, reduction fairness,
  and owner-applied cross-thread effects from ADR 0014 remain in force.
- Stable delivery addressing independent of scheduler placement, stage before
  wake, and BEAM per-sender-target FIFO from ADR 0022 remain in force.
- ADR 0014's separate `Process` and `Task` transfer and ADR 0022's mandatory
  single global producer/drain path are superseded for C3 production adoption.
- Same-owner send and run can remain free of shared directory, wake, and grant
  traffic while migration and remote ingress pay the required authority work.
- Pending spawn and specialized native execution no longer justify partial or
  parallel process lifecycles.
- Thread-affine Rust interop remains first class by making pinning an explicit
  resident eligibility result rather than forcing unsafe movement.
- Process density remains a gate. The contract does not mandate an `Arc`,
  mutex, timer record, attachment pointer, or grant word in every process.
- Same-process Rust-to-BEAM invocation consumes this one resident and run-lease
  contract. A companion evaluator or second native mailbox cannot satisfy it.
- Production work must proceed as a joined migration with focused evidence and
  bridge deletion. This ADR by itself changes no code, runtime behavior, public
  API, or performance result.

## References

- OTP reference manual, `system/doc/reference_manual/ref_man_processes.md`,
  "Delivery of Signals": the only signal ordering guarantee is order from one
  sending entity to one destination entity.
- OTP source, `erts/emulator/beam/erl_proc_sig_queue.c`,
  `erts_proc_sig_queue_try_enqueue_to_buffer`: sender identity selects the
  outer signal queue buffer to retain send order.
- [Runtime architecture ceiling removal](../plans/runtime-architecture-ceiling-removal.md)
- [Process ingress and control frontier inventory](../design/process/process-ingress-control-frontier-inventory.md)
- [Scheduler migration](../design/scheduler/scheduler-migration.md)
- [PID-directory and resident-layout tournament](../perf/experiments/pid-directory-resident-layout-tournament.md)
- [Owner/run-transfer lease tournament](../perf/experiments/run-transfer-lease-tournament.md)
- [Safe resident-store and run-lease physical choice](../perf/runs/resident-store-run-lease-choice-2026-08-11.md)
- [ArrivalIngress physical choice](../perf/runs/arrival-ingress-choice-2026-08-11.md)
