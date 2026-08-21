# Process migration and scheduler load balancing

Status: production uses fixed admission-home residency and performs no process
movement. The former thief-selected split `Process` and `Task` handoff has been
deleted. Production now owns each complete process and execution association in
one scheduler-local `ResidentStore` and drives it through `RunLease`. ADR 0043
selects owner-granted movement as the later replacement contract. The process
layer supplies fresh PID admission, `+P`, private directory generation,
stable-cell publication, exact route resolution, route epochs, and movement
capability precursors. The scheduler does not consume those movement
capabilities yet. No production transfer fence, recovery path, or owner-granted
transfer adoption is claimed here.

## Selected C3 boundary

[ADR 0043](../../decisions/0043-join-pid-admission-resident-and-transfer-authority.md)
retains dedicated scheduler threads, scheduler-local mutation, and
owner-applied cross-thread work. Production implements its
generation-stamped admission transaction, stable
`ArrivalCell`, scheduler-local stable slot and boxed-body cohort, single
queue-membership state, non-cloneable `RunLease`, and composite close.
Consuming transfer quiescence and owner-granted flight remain unintegrated.

The joined resident covers post-seat pending plans, lifecycle-only taskless
processes, lazy out-of-line real BEAM tasks, Rust hosts, and fibers. Generated,
JIT, async, yielding, and native-recursion continuation state remains inside
the real BEAM task. Opaque or thread-affine host and fiber payloads may remain
in exact-generation attachment stores. They pin the resident when required but
do not own a parallel PID, mailbox, wake, queue, or close lifecycle. Such a
resident never enters the flight protocol. Its final thread terminalizes and
destroys the attachment before exit; only then may movable cleanup transfer to
another scheduler.

The physical PID-directory segmentation, later arrival-frontier algorithm,
resident packing, attachment mobility, and balancing policy remain open to
measured implementation.

## Current local-only residency

Each scheduler's `ProcessKernel` owns resident-independent `ProcessState` and
one `ResidentStore`. The Store owns stable resident slots, boxed bodies, BEAM
tasks, and intrusive run lanes. Only the owning scheduler can dequeue, lease,
inspect, or mutate a resident. Sibling schedulers receive an opaque read-only
lane-depth observer for VM statistics, never a removal handle.

A process stays on its admission home for its complete lifetime. This applies
to ordinary execution, a fresh child, a parked receiver, and a scheduler above
the current `schedulers_online` count. A worker above that reported count still
runs its complete local event loop and can admit descendants spawned by its
residents. The count is reporting and configuration state until owner-granted
transfer can move a complete resident and its scheduler-local sources.

This policy is intentionally conservative. The removed handoff transferred a
`Process` and `Task` through separate storage authorities and could not preserve
the joined resident contract. Adapting it to `ProcessState` would have recreated
the split authority. Local-only residency remains correct while the consuming
owner-granted flight and recovery protocol remain unintegrated.

The VM-shared `PidDirectory` still publishes each generation-stamped live cell
and its stable producer route. `MigrationOverride` has a narrower compatibility
role: scheduler assembly records a resident whose fixed initial home differs
from the base PID resolver, and process exit removes that record. The run loop
never writes it and there is no in-flight interval where a route names an
absent resident.

Cross-owner delivery still consumes one exact route observation. Every receiver
re-resolves the observation before applying it. `Current` applies only to a
physical local resident, `Superseded` is restamped and reposted, and terminal or
corrupt relations fail closed. Scheduler-control and timer-access traffic keep
their explicit scheduler destinations. No migration request, payload, transit
buffer, or arrival-before-handoff exception remains.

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
wall-clock order. A future move may occur only between slots, after sends from
the previous slot have been staged, and the next slot cannot send until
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
narrow owners. A query racing a future move must be staged by exact VM, PID,
directory generation, route generation, and query generation. The current
numeric-home `SubstrateQuery::process_target` convention is not the C3
endpoint.

### Fixed-residency compatibility Loom boundary

`loom_current_routing_wake.rs` models the current fixed-residency compatibility
records below the Tokio-dependent process and scheduler crates. It does not
model the production generation-stamped cell, exact route epoch and wake
transport, or the complete target `ArrivalCell` protocol:

- the stable producer's mutex-protected staged buffer, acquire/release empty
  fast path, and close bit;
- the directory's exact `(id, serial) -> (home, producer)` publication;
- fresh static non-base placement by exact `(id, serial) -> home` key;
- the payload-free wake on the real loom-backed cross-scheduler channel; and
- the scheduler owner's serial status, pending-wake, and queue-membership
  decisions.

The model has one process, two scheduler homes, one sender, and a preemption
bound of three. Within that bound it establishes these conservation points:

- A stage racing a receive park is ingested either before the park-tail recheck
  or by the surviving wake on the next owner slot. The payload appears once and
  the runnable process has one queue token.
- Static non-base placement and the exact live route are published before an
  already-admitted resident is seated. A compatibility caller may still send a
  wake to the pure PID home. That home forwards the stale base-home wake, the
  fixed destination retains an early wake by exact key, and seating the
  resident replays retained wakes and ingests the producer. The resident never
  moves, and redundant wakes only coalesce against queue membership.
- Exit closure and stage share the producer lock. A stage that wins is drained
  exactly once by exit; a stage that loses is rejected. Reusing the numeric id
  with an advanced serial cannot deliver the old payload or wake to the
  replacement.

The serial-advance case closes and removes the old route before publishing a
different exact key. It proves that a stale producer cannot deliver its payload
or wake to that replacement. PID allocation, exact-key reuse after exhaustion,
lookup pins, and the final reclamation protocol remain outside this model.
Production staged-delivery wakes carry and revalidate the exact directory
generation, route epoch, producer, and state.

The harness does not invent a route epoch, wake sequence, publication frontier,
or resident generation. It also does not model NIF-send reservation waiting,
selective-receive index arithmetic, priority ordering, real term ownership,
timer and port migration, simultaneous multi-key sharding, or repeated
migration tournaments. Existing process tests cover reservations and inbox
arithmetic; scheduler integration tests cover the real records, resources, and
multi-scheduler drive loop. Those concerns remain separate evidence rather than
being inferred from this bounded model.

### PID-directory and resident-layout evidence

The current production records, routing protocol, and scheduler-local Store
remain authority. The historical RA-4 tournament selected segmented stable
ingress plus a local boxed resident for the bounded owner/run-transfer proof.
Production C3-D1 supplies a smaller hash-map directory with a nonwrapping
fresh PID, directory generation, stable cell, and migration-generation lease.
The production C3-D2 process-layer route foundation adds a nonwrapping route
epoch, coherent exact route resolution, an exact delivery-wake transport, and
an exact
`Active -> Moving -> Active(destination)` or `Active(source)` capability to
that same cell. Its pending-spawn tail now seats the complete Store resident,
changes the cell to `Active`, and only then publishes Store membership. A
deterministic lane-depth observer test finds no child at either pre-queue
boundary. Scheduler-wired file devices additionally hold
their synchronous PID result behind a scheduler publication acknowledgement,
including when the eventual reply routes to another scheduler. The scheduler
consumes exact delivery wakes and owns the complete boxed resident and run
lease, but does not adopt the movement capability, selected directory
segmentation, or transfer recovery protocol.

The selected candidate allocates 1,024-slot directory segments lazily across
64 VM-local shards. Each live stable slot carries PID id and serial, directory
generation, route generation, lifecycle state, and one stable arrival cell.
The owning scheduler holds an exact-generation Store entry whose `Box` owns the
complete `Process` and optional BEAM `Task`. Ordinary same-owner work follows
that local entry without touching the stable directory or wake line. The
tournament's measured byte counts remain evidence from that revision, not a
current layout promise. Future migration transfers one complete boxed body and
advances the route generation rather than splitting its records.

The production precursor's `ArrivalCell` value currently measures 48 bytes at
8-byte alignment on 64-bit Linux, before its `Arc` allocation, control block,
and hash-map bucket cost. The selected complete shadow cell measures 128 bytes
at 64-byte alignment. Those values describe different authority sets and do
not settle density; the existing 10K/100K layout and RSS packet remains open.

The layout decision is not a minimum-byte decision. An inline stable leased
cell uses fewer declared candidate bytes, but puts shared lease and stable-owner
access on local send and run paths. A split indexed hot layout adds duplicate
owners. The selected layout keeps the complete current resident control and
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

All production residents are currently pinned to their admission home. The
older per-process migration checks remain lifecycle metadata only where another
subsystem still needs them; they do not authorize movement. System processes,
trap-waiting processes, taskless Rust-side processes, port owners, fibers, and
tasks with a non-`Send` continuation therefore follow the same local-only rule
as every other resident.

Under ADR 0043, lack of an interpreter task is an explicit resident execution
kind rather than absence from the resident model. Taskless residents and BEAM
tasks without a pinned parent attachment may transfer when their complete state
is quiescent and `Send` under the selected safety boundary. A Rust-host or
fiber attachment remains pinned when its opaque or thread-affine contract
cannot make that proof. Declining a grant changes neither local execution nor
process lifecycle and requires no thief-popped token repair.

## Balancing policy

### Owner-grant contract and shadow evidence

Production currently performs no balancing movement. ADR 0043 selects a
generation-stamped, consuming owner-reservation protocol as the C3 contract.
The shadow-only RA-3 tournament and bounded proof provide precursor evidence;
they do not install that protocol in a scheduler.

In the selected candidate, an idle destination publishes coalesced demand in
a VM-local cell outside the process signal stream. A source owner offers the
exact generation. The destination performs a final drain before accepting, and
the source rechecks eligibility before moving a whole record. Fresh children
are preferred, recent IPC is a soft local-affinity hint, and same-NUMA demand
is preferred with fallback. Notifications prompt state polls but never carry
authority.

The deterministic packet removes harmful movement in its fixed scenarios and
substantially reduces shared lock and queue work relative to the deleted
victim-token path. Its bounded Loom model covers competing owners,
destination cancellation, eligibility loss, close, stale grants, and terminal
generation exhaustion. The exact result and counter boundary are in the
[owner-granted balancing tournament](../../perf/experiments/owner-granted-balancing-tournament.md).

The initial balancing model serializes record locations under one mutex. The
following bounded proof models a borrowing run lease and recoverable transfer
mapping. Production has adopted the local `ResidentStore` and `RunLease` half,
but not the grant or flight protocol. ADR 0043 additionally requires the owner
to consume an exhaustive resident-quiescence capability and the applicable
sender-target transfer fence. Recent-IPC evidence also needs a bounded measured
source. A later production policy routes every eligible direction through the
same grant and flight authority.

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
resident construction, routing, wake policy, and production integration remain
later work.

### Owner/run-transfer lease evidence

The completed safe run-transfer packet joined the exact RA-3
`Offered -> Accepted -> InFlight` handoff to ownership of one RA-4 boxed
resident. Its compiled candidate kernel was deleted after production selected
the fixed-home Store and borrowing local lease but rejected resident flight.
The durable packet remains evidence for the historical phase-to-location and
recovery analysis, not production movement authority.

The tournament established a plain scheduler-local owner and borrowing,
non-cloneable `RunLease<'a>`. Production now uses that local execution shape:
minting consumes or withdraws one membership token, and release parks, closes,
or republishes at most one token. It performs no shared atomic, lock,
notification, or recovery operation. Transfer is not a production lease
disposition. Same-owner delivery to an already runnable target withdraws it
before mutation or stages locally until ordinary dequeue.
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

This evidence closes the bounded RA-3/RA-4 transfer prerequisite. Production
integration currently stops at local lease and composite close. The next
movement surface must carry one complete boxed resident, provide bounded
non-failing recovery, and reconcile every actual ingress and control frontier.
It cannot restore the deleted split `Process` and `Task` transport.
RA-2 retains fragment and term-root authority. RA-6 retains activation and
statepoint authority. The exact counters, Loom proof, safety boundary, and
deletion requirements are in the
[owner/run-transfer lease tournament](../../perf/experiments/run-transfer-lease-tournament.md).

### Changing the online scheduler count

When `schedulers_online` decreases, a worker above the reported count retains
and services its existing residents. It continues to drain scheduler control,
exact ingress, timers, finalizers, and local runnable work, and a resident
running there can still spawn a local child. The count remains observable but
does not suppress the physical worker. This prevents stranded work without
inventing an incomplete transfer.

## Spawn placement

A BEAM `spawn` creates its child on the spawning scheduler and keeps it there.
The admission transaction publishes a static override only when that actual
home differs from the base PID resolver. A later owner-granted implementation
may compare placement policies, but fresh-child rehoming cannot precede the
complete resident and inherited-resource transfer boundary.

## Correctness invariants

- A resident's `Process`, optional `Task`, and lane membership have one
  scheduler Store owner.
- No sibling can mint an owner's lease or remove its lane token.
- A resident stays on its admission home until close or VM teardown.
- Static routing overrides describe actual initial placement only.
- Delivery never depends on an in-transit resident or migration buffer.
- Reducing `schedulers_online` does not abandon residents on a worker above the
  reported count.
- The later movement cut must consume one complete resident and cannot restore
  split record transport.

## Verification

The current policy and selected later protocol are covered at several levels:

- `pinned_residency_source_guard.rs` forbids the old request, payload, thief,
  pack, install, transit-buffer, and dynamic-override authorities.
- Store-lane tests prove that the cross-thread observer reports depth but
  cannot remove a token.
- scheduler-online tests prove that a worker above the reported online count
  retains full timer, ingress, child-admission, and runnable progress without
  evacuation.
- `pinned_spawn_placement.rs` drives real BEAM child creation and proves that
  admission-home placement plus a static override keeps sibling routing
  coherent. `pinned_residency_delivery.rs` covers dead-home delivery and a
  closed exact-route wake without any movement interval.
- `loom_current_routing_wake.rs` models the current stable producer, fixed
  static placement, exact-key close, owner-serial park, queue membership, stale
  base-home forwarding, and serial-advancing replacement. It proves
  conservation without movement or exact-key reuse.
- `loom_owner_grant.rs` proves the selected shadow reservation transitions,
  notification independence, close authority, and terminal demand-generation
  exhaustion. It does not claim production record ownership has changed.
- `loom_pid_directory_reclamation.rs` proves the selected shadow directory's
  lookup-pin and queued-admission lifetime, stale-route rejection, move-close
  authority, reuse, and terminal generation behavior. It does not claim
  production storage or PID generation has changed.
- owner-grant and resident-layout Loom tests remain inactive evidence for the
  later consuming transfer.
- ordinary real `.beam` and differential suites retain BEAM-observable process,
  message-ordering, and scheduler-count coverage without claiming OTP's private
  balancing policy.

## Implementation labels

Older ADRs and history use the following labels for the deleted split-record
implementation:

- M1: record handoff, routing overrides, and migration-race delivery;
- M2: idle pull and anti-thrash guards;
- M3: static spawn residency and routing coherence;
- M4: deterministic fairness coverage;
- M5: periodic push rebalancing; and
- M6: optional first-enqueue spawn placement.

These labels grant no current authority. New movement work follows the joined
resident and owner-grant contract above.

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
