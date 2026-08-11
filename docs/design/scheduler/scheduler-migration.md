# Process migration and scheduler load balancing

Status: the first sections describe the implemented split-record migration.
ADR 0043 selects its C3 replacement contract. C3-D1 has adopted the fresh-PID,
`+P`, private directory generation, stable-cell publication, and migration
generation retention prefix. The C3-D2 route foundation adds coherent exact
route resolution, route epochs, and
`Active -> Moving -> Active(destination)` or `Active(source)` capability
precursors. Staged cross-owner delivery and its receiver wake now consume exact
route observations. This scheduler still has no `begin_migration` call site
and has not adopted the movement capability. No production boxed-resident,
ordering-frontier, final wake frontier, reclamation, or owner-granted transfer
adoption is claimed here.

## Selected C3 boundary

[ADR 0043](../../decisions/0043-join-pid-admission-resident-and-transfer-authority.md)
retains dedicated scheduler threads, scheduler-local mutation, and
owner-applied cross-thread work. It replaces the architectural endpoint of the
current handoff with one generation-stamped admission transaction, stable
`ArrivalCell`, scheduler-local stable slot and boxed-body cohort, single
queue-membership state, non-cloneable `RunLease`, consuming quiescence, and
owner-granted transfer.

The joined resident covers post-seat pending plans, lifecycle-only taskless
processes, lazy out-of-line real BEAM tasks, Rust hosts, and fibers. Generated,
JIT, async, yielding, and native-recursion continuation state remains inside
the real BEAM task. Opaque or thread-affine host and fiber payloads may remain
in exact-generation attachment stores. They pin the resident when required but
do not own a parallel PID, mailbox, wake, queue, or close lifecycle. Such a
resident never enters the flight protocol. Its final thread terminalizes and
destroys the attachment before exit; only then may movable cleanup transfer to
another scheduler.

The physical PID-directory segmentation and reclamation, arrival queue
algorithm, resident hot and cold layout, attachment representation, and
balancing policy remain open to measured implementation. The existing
split-record sections below remain accurate production documentation until the
C3 migration deletes them.

## Why migration moves records

Each DREAM scheduler owns its process table, task pool, and run queues. A run
queue contains pids, while the corresponding lifecycle `Process` and interpreter
`Task` records live by value in that scheduler's tables. Another scheduler may
inspect a `crossbeam_deque::Stealer`, but the pid it obtains is only a scheduling
token. It cannot use the victim's records directly.

OTP uses shared process control blocks and changes a process's run-queue pointer
when it migrates. DREAM keeps the common execution path free of shared process
locks, so migration instead transfers the two owned records. This makes a rare
migration more expensive in exchange for keeping ordinary process execution
single-owner and lock-free.

The ownership rule remains simple: a scheduler mutates only records it owns.
Cross-scheduler work arrives through its inbox and is applied at a slot boundary
under that scheduler's `&mut` access.

## Migration handoff

An idle scheduler pulls work with a request and handoff:

```text
thief                                  victim
-----                                  ------
select pid from a Stealer
send MigrateRequest(pid, thief)  --->  drain request at a slot boundary
                                       check eligibility and cooldown
                                       remove Process and Task
                                       publish the new routing override
install Process and Task          <--- send Migrate(payload)
ingest staged delivery
wake and enqueue the process
```

The `Stealer` pop selects a candidate; it does not transfer ownership. Only the
victim may remove the records from its tables. If the victim declines the
request, it restores the run-queue token so the local process is not stranded.

`MigratableProcess` carries:

- the pid and whether the process should be runnable after installation;
- the lifecycle `Process`, including its heap, inbox, signals, links, monitors,
  flags, status, and other process state; and
- the interpreter `Task`, including registers, stack, instruction position,
  module reference, reductions, and scheduling metadata.

The payload travels as `CrossSchedSignal::Migrate(MigratePayload)`. The
cross-scheduler transport lives below the process and scheduler layers, so
`MigratePayload` erases the concrete record type behind a small trait object.
The destination downcasts it exactly once when installing the handoff. A
migration payload must never be cloned because it represents one live process
identity and one process-owned heap.

Push rebalancing and offline-scheduler evacuation use the same record transfer
without the request round trip: the initiating scheduler already owns the
records and can pack them directly.

## Routing during migration

A pid's initial scheduler is derived from the configured home resolver. The
VM-shared `PidDirectory` publishes its generation-stamped live cell and optional
`(home, producer)` route together. Scheduler assembly can fill a missing route
for a pre-wiring resident only once, with its exact PID and directory generation.
Once a process moves, that cell's validated stable-producer route changes home,
but the separate `MigrationOverride` also records the actual scheduler for the
current compatibility resolver. Both are scrubbed when the process exits. A
later migration still updates both split scheduler authorities. The
process-layer cell also owns a nonwrapping route epoch and an exact
`Active -> Moving -> Active(destination)` or `Active(source)` capability. One
cell read resolves its exact PID, directory generation, epoch, exhaustive
routed state, and stable producer together. Cross-owner delivery consumes that
observation, but movement begin does not. The handoff's
`prepare_route_home_update` compatibility adapter pins the exact cell while
the destination seats, then advances the route epoch with the home update.
`MigrationOverride` remains a separate movement placement bridge.

The override is published before the handoff is sent. That creates a short
period in which routing names the destination but the records have not arrived.
DREAM closes the resulting races in three ways:

- Cross-scheduler delivery variants are staged through the exact route's
  migration-stable inbox producer. The producer moves with the process, and the
  destination ingests it immediately after installing the records.
- The paired wake carries that same exact route observation. Every receiving
  scheduler re-resolves it. `Current` applies only to a physical resident;
  `Superseded` is restamped and reposted before action; terminal relations fail
  closed.
- An exact wake which reaches the announced destination before the handoff is
  retained in `pending_migration_arrivals` by `ExactRouteKey`. Installation
  seats the records, advances the compatibility route, and reclassifies each
  retained record. Raw PID controls remain separately buffered in
  `pending_migration_controls`.
- Installation also ingests the stable producer and queues an idempotent wake,
  preserving the existing safety backstop during the split migration.

Migration control messages and scheduler-owned timer access are routed by an
explicit scheduler index and are not forwarded as process delivery.

Every routed cross-scheduler record advances a sequentially consistent
generation owned by its source scheduler. Source cells are cache-line-separated
so ordinary distributed execution does not serialize all schedulers through a
single atomic cache line. Applied-quiescence fences snapshot the complete
generation vector only after the final participant takes the acknowledgement
mutex. A source change during a round therefore forces another round without
allowing a pre-lock snapshot to miss work routed before the final arrival.

These rules also preserve the current producer's delivery order. The BEAM law
which C3 must retain is narrower and more precise: signals from one sending
entity to one target remain in send order. Unrelated senders have no global
wall-clock order. A process migrates only between slots, after sends from its
previous slot have been staged, and its next slot cannot send until
installation completes.

ADR 0043 therefore does not require a local direct arrival to drain remote
staging from unrelated senders. It requires a consuming transfer fence before
a migrated sender runs or a migrated target exposes a path-changing direct
arrival. That fence accounts for causally prior work from the affected
sender-target lanes before later work in those lanes becomes observable. The
physical sender-lane or frontier mechanism remains open.

The same exact-route rule applies to substrate operations. `RustlerNifSend` and
`KillProcess` are effects admitted against the target generation. Resident
summaries and per-process memory contributions require inspection authority.
Lifecycle, identity, registry, topology, and declared fanout queries use their
narrow owners. A query racing migration is staged or buffered by exact VM,
PID, directory generation, route generation, and query generation. The current
numeric-home `SubstrateQuery::process_target` and
`pending_migration_queries` conventions are not the C3 endpoint.

### Current-record Loom boundary

`loom_current_routing_wake.rs` is retained as a historical model of the
pre-C3-D1 routing and wake records. It does not model the production
generation-stamped cell, exact route epoch and wake transport, or the complete
target `ArrivalCell` protocol:

- the stable producer's mutex-protected staged buffer, acquire/release empty
  fast path, and close bit;
- the directory's exact `(id, serial) -> (home, producer)` publication;
- the migration override's exact `(id, serial) -> home` value;
- the payload-free wake on the real loom-backed cross-scheduler channel; and
- the scheduler owner's serial status, pending-wake, and queue-membership
  decisions.

The model has one process, two scheduler homes, one sender, and a preemption
bound of three. Within that bound it establishes these conservation points:

- A stage racing a receive park is ingested either before the park-tail recheck
  or by the surviving wake on the next owner slot. The payload appears once and
  the runnable process has one queue token.
- A sender may clone the old directory home while migration is in progress.
  Its payload remains in the stable producer. The old home forwards the stale
  wake, the destination retains an early wake by exact key, and destination
  installation seats the record, replays retained wakes, and ingests the
  producer. Redundant wakes only coalesce against queue membership.
- Exit closure and stage share the producer lock. A stage that wins is drained
  exactly once by exit; a stage that loses is rejected. Reusing the numeric id
  with an advanced serial cannot deliver the old payload or wake to the
  replacement.

The same harness recorded one exact counterexample against the former wrapping
PID allocator. Repeating the complete `(id, serial)` key let a queued
payload-free wake from the previous occupant schedule the replacement
spuriously. The
production process-bound allocator now refuses wrap and every fresh reservation
receives a nonreusable directory generation, closing the identity-allocation
half of that counterexample. Production staged-delivery wakes now carry and
revalidate the exact directory generation, route epoch, producer, and state.
PID reuse, lookup pins, and the final reclamation protocol remain unimplemented,
so the historical model is not a proof of those later phases.

The harness does not invent a route epoch, wake sequence, publication frontier,
or resident generation. It also does not model NIF-send reservation waiting,
selective-receive index arithmetic, priority ordering, real term ownership,
timer and port migration, simultaneous multi-key sharding, or repeated
migration tournaments. Existing process tests cover reservations and inbox
arithmetic; scheduler integration tests cover the real records, resources, and
multi-scheduler drive loop. Those concerns remain separate evidence rather than
being inferred from this bounded model.

### Shadow PID-directory and resident-layout selection

The current production records and routing protocol above remain authority. A
shadow-only RA-4 tournament selects the segmented stable-ingress plus local
boxed-resident endpoint for the bounded owner/run-transfer proof below.
Production C3-D1 now supplies a smaller hash-map precursor with a nonwrapping
fresh PID, directory generation, stable cell, and migration-generation lease.
The production C3-D2 process-layer route foundation adds a nonwrapping route
epoch, coherent exact route resolution, an exact delivery-wake transport, and
an exact
`Active -> Moving -> Active(destination)` or `Active(source)` capability to
that same cell. Its pending-spawn tail pins the exact generation, seats Task
plus `Runnable` state
privately, changes the cell to `Active`, and only then publishes membership
plus the Chase-Lev token. A deterministic cloned-stealer test finds no child at
either pre-queue boundary. Scheduler-wired file devices additionally hold
their synchronous PID result behind a scheduler publication acknowledgement,
including when the eventual reply routes to another scheduler. The scheduler
consumes exact delivery wakes but does not adopt the movement capability,
selected segmentation, complete lifecycle, boxed resident, run lease,
reclamation, or transfer protocol.

The selected candidate allocates 1,024-slot directory segments lazily across
64 VM-local shards. Each live stable slot carries PID id and serial, directory
generation, route generation, lifecycle state, and one stable arrival cell.
The owning scheduler separately holds an exact-generation local entry whose
`Box` contains the complete 832-byte `Process` and 568-byte `Task` in the
production `unsafe-arena` configuration. Ordinary
same-owner work follows that local entry without touching the stable directory
or wake line. Migration transfers the box pointer and advances the route
generation, rather than carrying the 1,400-byte resident extent by value.

The production precursor's `ArrivalCell` value currently measures 48 bytes at
8-byte alignment on 64-bit Linux, before its `Arc` allocation, control block,
and hash-map bucket cost. The selected complete shadow cell measures 128 bytes
at 64-byte alignment. Those values describe different authority sets and do
not settle density; the existing 10K/100K layout and RSS packet remains open.

The layout decision is not a minimum-byte decision. An inline stable leased
cell uses fewer declared candidate bytes, but puts shared lease and stable-owner
access on local send and run paths. A split indexed hot layout adds duplicate
owners before the process, task, and register-bank split has an accepted
protocol. The selected layout keeps the complete current resident control and
wins the fixed local-path and migration work. Its exact current-map bytes are
only a strict lower bound because map buckets are opaque. Candidate
one-GiB populations cover known layout bytes only and are not safe-capacity
claims.

The target state machine is `Vacant -> Active -> Moving -> Active`, with
`Active` or `Moving` able to enter `Closing -> Dead -> Vacant`. Lookup pins and
admission reservations keep the old entry and resident alive. An admission
reservation moves into the queued arrival, so reclamation cannot race a
payload admitted before close. Reuse advances PID serial and directory
generation; migration advances route generation. Every counter terminalizes
before wrap.

`loom_pid_directory_reclamation.rs` uses a stable Loom slot and the real
Loom-backed cross-scheduler channel. It proves close versus lookup and
admission, queued-arrival cleanup, reservation retention during movement,
dead-to-vacant reuse, stale-route rejection, move versus close, and terminal
directory, route, and serial generation behavior. Production fresh-PID
allocation and directory generation now terminalize before wrap, and the
process-layer movement capability declines before route-epoch wrap. Scheduler
movement adoption, reuse, pins, and reclamation must still adopt the target
protocol.

The local no-shared-line path also depends on an explicit ordering edge. The
destination must consume the transfer fence for causally prior control and
sender-target work that can affect the migrated resident before seating the
exact route and making that resident runnable. It need not drain unrelated
sender lanes merely because their entries were published earlier in wall-clock
time. Pointer stability does not make the allocation cache-warm or NUMA-local,
so production evidence must retain first-destination body, queue, and heap
touches.

The exact counter packet, Rust layout arithmetic, Loom boundary, and remaining
production prerequisites are in the
[PID-directory and resident-layout tournament](../../perf/experiments/pid-directory-resident-layout-tournament.md).

## Eligibility and scheduler-bound state

A process may migrate only when both lifecycle and scheduler checks pass.
Current lifecycle checks reject system processes, trap-waiting processes,
processes with pending introspection, and processes explicitly marked
`migration_pinned`. The scheduler also pins a process that owns a port, because
port callbacks belong to that scheduler. A runnable task holding a non-`Send`
CPU BIF continuation is pinned until that continuation completes.

Socket operations use the shared Tokio runtime and are not generally pinned by
mid-flight stealing. Trap-waiting still pins the process while an operation is
suspended.

In current production, taskless Rust-side processes do not have an interpreter
record to transfer and remain on their scheduler. A declined transfer leaves
both records local and repairs any scheduling token removed during candidate
selection.

Under ADR 0043, lack of an interpreter task is an explicit resident execution
kind rather than absence from the resident model. Taskless residents and BEAM
tasks without a pinned parent attachment may transfer when their complete state
is quiescent and `Send` under the selected safety boundary. A Rust-host or
fiber attachment remains pinned when its opaque or thread-affine contract
cannot make that proof. Declining a grant changes neither local execution nor
process lifecycle and requires no thief-popped token repair.

## Balancing policy

### Owner-grant contract and shadow evidence

The current pull and push behavior below remains production authority. ADR 0043
selects a generation-stamped, consuming owner-reservation protocol as the C3
contract. The shadow-only RA-3 tournament and bounded proof provide precursor
evidence; they do not install that protocol in a scheduler.

In the selected candidate, an idle destination publishes coalesced demand in
a VM-local cell outside the process signal stream. A source owner offers the
exact generation. The destination performs a final drain before accepting, and
the source rechecks eligibility before moving a whole record. Fresh children
are preferred, recent IPC is a soft local-affinity hint, and same-NUMA demand
is preferred with fallback. Notifications prompt state polls but never carry
authority.

The deterministic packet removes harmful movement in its fixed scenarios and
substantially reduces shared lock and queue work relative to the current
victim-token path. Its bounded Loom model covers competing owners,
destination cancellation, eligibility loss, close, stale grants, and terminal
generation exhaustion. The exact result and counter boundary are in the
[owner-granted balancing tournament](../../perf/experiments/owner-granted-balancing-tournament.md).

The initial balancing model serializes record locations under one mutex. The
following bounded proof models a concrete borrowing run lease and recoverable
transfer mapping. Production still stores `Process` and `Task` separately and
has not adopted either protocol. ADR 0043 additionally requires the owner to
consume an exhaustive resident-quiescence capability and the applicable
sender-target transfer fence. Recent-IPC evidence also needs a bounded measured
source. All-busy push balancing and offline evacuation remain separate current
mechanisms; C3 routes every eligible direction through the same grant and
flight authority.

The selected packed cell now has a production-safe authority wrapper in
`dreamvm-resources`, but the scheduler still does not consume it. The wrapper
replaces raw numeric transitions with move-only table, home, generation, grant,
owner, recovery, lifecycle, and terminal-cleanup capabilities. The only source
operation that receives a candidate first wins `Accepted -> InFlight`; a
losing close returns both inputs without publishing an owner. It preallocates
one exact recovery slot per destination. Successful ownership transfer does
not touch that slot; exceptional flight drop deposits there without allocation.
The topology-aligned home and lifecycle handle arrays remain table overhead for
the density packet. Queue publication, resident eligibility, sealed exclusive
resident construction, routing, wake policy, and deletion of the current thief
path remain later integration work.

### Shadow owner/run-transfer lease selection

The safe `run-transfer-tournament` kernel joins the exact RA-3
`Offered -> Accepted -> InFlight` handoff to ownership of one RA-4 boxed
resident. Grant phase, execution phase, and physical box location are separate
axes. A checked phase-to-location matrix admits one source slot, source-local
extraction guard, flight owner, outbound envelope, channel payload, installer,
destination slot, recovery owner, terminal cleanup owner, or completed drop at
a time. The grant boundary itself exposes no guarded owner in `Accepted`.

Ordinary execution uses a plain scheduler-local owner and a borrowing,
non-cloneable `RunLease<'a>`. Minting it consumes or withdraws the one local
queue-membership token, and release parks, closes, transfers, or republishes
one token. It performs no shared atomic, lock, notification, or recovery
operation. Same-owner delivery to an already runnable target either performs
that withdrawal before mutation or stages locally until ordinary dequeue.
Extraction requires exact VM-domain, PID, directory, route, demand, and grant
generations plus RA-6 root, effect, native, GC, and record-borrow quiescence. A
source-local extraction guard feeds its sealed candidate and accepted grant
into one operation that first wins `Accepted -> InFlight`. Losing that
transition returns both inputs for local repair. Flight, envelope, channel
payload, and installer cleanup move the one box to bounded VM recovery on
unwind or teardown.

The real channel has no recoverable enqueue-error return, so the proof treats
pre-send refusal, post-`InFlight` unwind, successful send, and receiver teardown
as distinct paths. An empty drain after visible `InFlight` proves that grant
phase and notification do not imply a queued payload. Successful installation
and rollback reconcile the bounded ingress frontier, consume the applicable
causal transfer fence, and bind the exact route before publishing runnable
work. This orders same-lane effects without imposing a global drain on
unrelated senders.

Scheduler closure is not process death for a movable resident. A live
destination installs after source loss, a live source accepts rollback after
destination loss, and an explicit third scheduler recovers after both endpoints
disappear. A resident with a thread-affine attachment never reaches
`FlightOwner`. Before its final OS thread exits, a finalizer, unwind, or join
guard closes admission, terminalizes the resident, and polls or destroys the
attachment there. Generic recovery cannot operate or resurrect it. Abrupt
thread or host-process disappearance without that finalizer is terminal rather
than an in-process recovery case. Only process close and VM teardown drop the
resident. Failed or exhausted grant cells still permit local execution, and
generation counters refuse wrap.

This closes the bounded RA-3/RA-4 prerequisite, not production integration.
The migration transport is already move-only: `CrossSchedSignal` does not
implement `Clone`, migration payloads expose no `clone_box` method, and the
old panicking `MigratableProcess::clone_box` bridge is gone. The remaining
migration surface must combine `Process` and `Task` under one physical owner,
audit the existing unconditional `MigratableProcess` `unsafe impl Send`,
provide bounded non-failing recovery, and reconcile every actual ingress and
control frontier. RA-2 retains fragment and term-root authority. RA-6 retains
activation and statepoint authority. The exact counters, Loom proof, safety
boundary, and deletion requirements are in the
[owner/run-transfer lease tournament](../../perf/experiments/run-transfer-lease-tournament.md).

### Pull from an idle scheduler

Before an empty scheduler parks, it probes siblings in rotating order. It
selects from the victim's lower-priority queues first so the victim retains its
urgent work. One probe takes half of a qualifying lane, capped by
`STEAL_BATCH_CAP`.

The pull path is bounded by:

- `STEAL_MIN_VICTIM_LEN = 2`, so a scheduler keeps its last runnable process;
- `STEAL_COOLDOWN_SLOTS = 16`, so a newly arrived process cannot immediately be
  stolen back;
- `STEAL_BATCH_CAP = 8`; and
- one sibling sweep per idle attempt before parking.

The request and handoff each wake their destination's scheduler inbox.

### Push from an overloaded scheduler

Idle pulling cannot help when every sibling remains busy. Every
`REBALANCE_INTERVAL_SLOTS = 512` slots, an active scheduler compares its queue
depth with the shortest sibling. If the difference exceeds
`PUSH_IMBALANCE_WATERMARK = 4`, it moves up to `PUSH_BATCH_CAP = 8` candidates
from its lower-priority tail toward that sibling.

Push reuses the migration cooldown and eligibility checks. It transfers records
directly because the overloaded scheduler is both selector and owner.

### Changing the online scheduler count

When `schedulers_online` decreases, an offline scheduler evacuates migratable
runnable work onto the remaining online schedulers using the same direct
handoff. Pinned residue continues to be serviced rather than being abandoned on
a parked scheduler. Raising the count allows those schedulers to participate
again.

## Spawn placement

A BEAM `spawn` initially creates its child on the spawning scheduler. The
default keeps that child local and publishes an override that makes routing
agree with actual residency. Idle stealing and periodic push may redistribute
the child later.

Optional first-enqueue placement distributes fresh children round-robin across
the scheduler set. It uses the same handoff before a child runs its first slot.
This mode is useful for resource-free compute trees, but it is not enabled for
the serving daemon: a newly spawned handler may already inherit a socket
resource whose ownership is not transferred by the process handoff. That
resource boundary must be solved before first-enqueue placement is safe for such
workloads.

Whether placement is enabled or not, each child gets an override for its actual
home. Routing must never infer a home that disagrees with residency.

## Correctness invariants

- A process's `Process` and `Task` records have one owner and are installed
  together before the process becomes runnable.
- A process is never run while its records are in transit.
- Staged messages, signals, links, monitors, process heap, and interpreter state
  move with the same process identity.
- Delivery that races a handoff is staged, forwarded, or buffered; it is never
  silently dropped because the records are temporarily absent.
- Per-sender-target signal order survives migration; unrelated senders are not
  assigned a global wall-clock order.
- Trap-waiting, explicitly pinned, and port-owning processes do not migrate.
- Declining a candidate restores its run-queue token.
- Migration is bounded by backlog thresholds, batch caps, cooldowns, and probe
  budgets, so load balancing cannot become a ping-pong loop.
- A one-scheduler runtime has no sibling handoff path and retains the same
  observable behavior.

## Verification

The protocol is covered at several levels:

- `migration_handoff.rs` moves a live process with mailbox, link, and monitor
  state and checks forwarding and override cleanup.
- `migration_mailbox_strand.rs` and the migration fault-injection points exercise
  delivery and wake races during the in-transit window.
- `loom_migration.rs` models exactly-once installation, send ordering, override
  publication, and arrival-before-handoff ordering.
- `loom_current_routing_wake.rs` mirrors the current stable producer, exact pid
  key, unversioned route, close, owner-serial park, and queue membership. It
  proves bounded stage, wake, migration, exit, and ordinary id-reuse
  conservation and pins exact-key wrap as a missing future authority.
- `loom_owner_grant.rs` proves the selected shadow reservation transitions,
  notification independence, close authority, and terminal demand-generation
  exhaustion. It does not claim production record ownership has changed.
- `loom_pid_directory_reclamation.rs` proves the selected shadow directory's
  lookup-pin and queued-admission lifetime, stale-route rejection, move-close
  authority, reuse, and terminal generation behavior. It does not claim
  production storage or PID generation has changed.
- `steal_on_idle.rs` checks redistribution, progress, bounded migration, and the
  one-scheduler case.
- `fairness_redistribution_oracle.rs` uses real `.beam` fixtures for balanced and
  producer/consumer workloads, covering both pull and push.
- `spawn_placement_rehoming.rs` checks static placement and routing coherence;
  `spawn_placement_balancing.rs` checks optional first-enqueue spreading.
- `schedulers_online_park.rs` checks evacuation, parking, reactivation, and the
  all-online control case.

Fairness tests assert progress and bounded migration rather than trying to match
OTP's private balancing decisions. Observable BEAM behavior, such as message
ordering and process results, remains subject to the normal differential tests.

## Implementation labels

Older ADR and source comments use the following labels. They name completed
slices, not pending phases:

- M1: record handoff, routing overrides, and migration-race delivery;
- M2: idle pull and anti-thrash guards;
- M3: static spawn residency and routing coherence;
- M4: deterministic fairness coverage;
- M5: periodic push rebalancing; and
- M6: optional first-enqueue spawn placement.

## References

- [ADR 0014](../../decisions/0014-multi-scheduler-runtime.md) defines the
  single-owner scheduler architecture and migration invariants.
- [ADR 0022](../../decisions/0022-decouple-delivery-from-scheduler-placement.md) defines the
  migration-stable inbox producer and wake-hint model.
- [ADR 0043](../../decisions/0043-join-pid-admission-resident-and-transfer-authority.md)
  defines the selected joined PID, resident, sender-target ordering, wake,
  close, and consuming owner-grant contract.
- [`dreamvm-sched`](../../crates/dreamvm-sched.md) documents the scheduler crate's
  public scope.
- OTP source: `erts/emulator/beam/erl_process.c` and `erl_process.h`, especially
  `erts_try_change_runq_proc`, `try_steal_task_from_victim`,
  `try_steal_task`, and `check_balance`.
