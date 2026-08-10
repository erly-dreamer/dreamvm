# Owner/run-transfer lease tournament

- **Lever**: Join the selected RA-3 owner grant to exclusive ownership of the
  selected RA-4 boxed resident without adding shared work to local execution.
- **Branch**: landed as a safe shadow-only decision packet.
- **Status**: the borrowing local run lease, recoverable source guard, and
  move-only pointer envelope close the bounded RA-3/RA-4 ownership prerequisite.
  Production storage and migration remain unchanged.
- **Current state**: during migration, production removes the separate
  `Process` and `Task` records from their scheduler tables, packs their
  1,392-byte declared Rust extent into a by-value migration payload, and
  carries that payload through the cloneable cross-scheduler signal enum.
- **Selected state**: one scheduler-local owner holds one
  `Box<ResidentBody { Process, Task }>`. A non-cloneable source guard bridges
  extraction to `Accepted -> InFlight`; the channel and installer then move
  that same box authority. Failure enters a bounded VM recovery owner.
- **Attribution target**: exact declared operations and Rust layouts under fixed
  logical work. Bytes name a Rust ownership extent, not measured memory traffic.
- **Safe/unsafe**: the packet is safe Rust. Its tracked byte body is not evidence
  that the real process graph is `Send`.

## Decision

Retain the boxed-pointer transfer protocol for the next production design
slice. It preserves the RA-4 local-path choice: ordinary execution uses a plain
scheduler-local owner and a borrowing `RunLease<'a>`. No atomic, lock, queue,
notification, or recovery-coordinator operation occurs in the fixed local-run
work. The Rust borrow excludes a second local run lease, extraction, and local
record mutation until the lease drops. An `Rc` marker additionally makes the
lease neither `Send` nor `Sync`.

Transfer begins only after RA-6 quiescence publishes roots and a resumable
effect phase and releases native activation, GC borrowing, and every record
borrow. The exact accepted grant and VM-domain, PID, directory, route, demand,
and grant generations are revalidated before extraction. A source-owned guard
then takes the box. `Accepted -> InFlight` and route-generation advance happen
while that guard remains armed. Failure or unwind before channel publication
cannot lose the box: dropping the guard deposits the one owner into bounded VM
recovery. After `Sender::send`, the real channel owns the move-only envelope.

The recovery coordinator is not part of successful transfer or local
execution. Failure-side guard, envelope, or installer drop performs one bounded
deposit, and an owner later polls once to reconcile route and ingress before
publishing runnable work. This is a shadow recovery mechanism, not a promise
that a production destructor may allocate, block indefinitely, or report a
fallible send. Production needs a preallocated or otherwise bounded recovery
sink with a non-failing ownership handoff.

Grant-cell failure and exhaustion disable balancing for that cell; they do not
kill or brick the process. The packet executes another local run turn after
both terminal states. Only explicit process close and VM teardown dispose the
resident. Scheduler endpoint loss reroutes it.

This decision still is not permission to rewrite production migration. The
move-only signal boundary, actual `Send` certification, stable-ingress mapping,
and RA-2/RA-6 production authorities below remain integration prerequisites.

## Reproduce

Run the deterministic packet and bounded Loom proof with:

```console
cargo test -p dreamvm-sched --features run-transfer-tournament \
  run_transfer_tournament --lib
cargo run -q -p dreamvm-sched --features run-transfer-tournament \
  --example run_transfer_tournament_packet
RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources \
  --test loom_run_transfer_lease
```

The example prints every size, operation counter, outcome, state trace, and
conservation result. Counts are independent of host load. Opaque allocator and
operating-system work is not guessed.

## Independent authority axes

The proof does not overload one enum with unrelated meanings.

`GrantPhase` is only the RA-3 demand cell:

```text
Idle -> Demand -> Offered -> Accepted -> InFlight -> Idle(g + 1)
  |         |          |          |             \-> Exhausted
  |         |          |          +-> ClosingInFlight -> Closed
  |         |          +-> Idle(g + 1) | Exhausted
  |         +-> Idle(g + 1) | Exhausted
  +-> Failed | Exhausted
```

`Failed` and `Exhausted` are terminal for future grants, not for resident
execution. `ClosingInFlight -> Closed` is reserved for process close or VM
teardown.

`ResidentPhase` names execution and transfer state:

```text
SeatedIdle -> Running -> SeatedIdle
SeatedIdle -> Reserved -> InFlight -> Installing -> SeatedDestination
                         |             |
                         +-> Recovering+-> SeatedIdle | SeatedDestination
                         +-> ClosingProcess -> Dead
```

`ResidentLocation` names the one physical owner:

```text
SourceSlot -> SourceTransferGuard -> OutboundEnvelope -> Channel
                                                        -> Installer
                                                        -> DestinationSlot
                                                        -> RecoveryQueue
                                                        -> TerminalCleanup
RecoveryQueue -> SourceSlot | DestinationSlot | RecoverySchedulerSlot
TerminalCleanup -> Dropped
```

The guard, envelope, and installer do not implement `Clone`.

### Reachable phase-to-location matrix

Every trace point is checked against this matrix:

| Grant phase | Resident phase | Exact box location |
| --- | --- | --- |
| `Idle`, `Exhausted`, or `Failed` | `SeatedIdle` or `Running` | source slot |
| `Idle`, `Exhausted`, or `Failed` | `SeatedDestination` or `Running` | destination or recovery-scheduler slot |
| `Demand`, `Offered`, or `Accepted` | `SeatedIdle` | source slot |
| `Accepted` | `Reserved` | source transfer guard |
| `Accepted` | `Recovering` | recovery queue after pre-flight guard cleanup |
| `InFlight` | `InFlight` | guard, outbound envelope, or channel |
| `InFlight` | `Installing` | installer |
| `InFlight` or `ClosingInFlight` | `Recovering` | recovery queue |
| `ClosingInFlight` | `ClosingProcess` | guard, envelope, channel, installer, recovery queue, or terminal cleanup |
| `Closed` | `ClosingProcess` | terminal cleanup |
| `Closed` | `Dead` | dropped |

Close flags cannot take a box from a guard, channel, or installer. They change
the later disposition of that exact owner.

## Capability and layout boundary

Every capability includes the DREAM VM domain. A grant additionally binds PID
id and serial, directory generation, source and destination, route generation,
demand generation, and grant generation. Flight adds the exact advanced route
generation. Old or foreign capabilities cannot extract, install, recover, or
resurrect a resident. Demand and route generation refuse wrap.

The exact current 64-bit Linux Rust layouts are:

| Value | Size | Alignment or note |
| --- | ---: | --- |
| `Process` | 824 B | complete safe-collector lifecycle record |
| `Task<LatencyPolicy>` | 568 B | complete execution record |
| `ResidentBodyLayout` | 1,392 B | alignment 8 B |
| `Box<ResidentBodyLayout>` | 8 B | owning pointer only |
| `ResidentIdentity` | 24 B | VM, PID, and directory identity |
| `GrantCapability` | 56 B | exact accepted grant |
| `TransferCapability` | 64 B | grant plus flight route |
| `IngressFrontier` | 24 B | bounded ordering control |
| Borrowing `RunLease` | 16 B | transient scheduler-stack value |
| `ActivationQuiescence` | 5 B | shadow predicate fields |
| Current by-value envelope layout | 1,480 B | capability, ingress, resident extent |
| Boxed-pointer envelope layout | 96 B | capability, ingress, owning pointer |
| Persistent bridge bytes per process | 0 B | no new resident field |

The envelope difference is 1,384 bytes because the 1,392-byte inline resident
is replaced by one 8-byte owning pointer. Allocator headers, box allocation,
channel capacity, scheduler maps, and recovery storage are excluded. The
pointer is still dereferenced and the destination still pays its first body,
queue, and heap touches.

The tracked shadow body has the same byte extent only to exercise move and drop
ownership. It does not contain real terms, roots, fragments, yielding BIFs, or
native activation and therefore makes no thread-safety claim.

## Fixed logical work

The packet covers:

- 64 local run turns;
- eight successful transfers;
- rejected and expired grants;
- accepted-before-extraction destination close and cancellation;
- roots unpublished, effect not resumable, native activation live, GC borrow
  live, and concurrent record borrow;
- preparation refusal before `Sender::send`;
- unwind after `InFlight` and before `send`;
- queued payload teardown;
- explicit rollback, install failure, and terminal grant-protocol failure;
- source endpoint, destination endpoint, and simultaneous endpoint close;
- explicit process close and VM teardown; and
- terminal demand- and route-generation exhaustion.

Every scenario starts with one resident except successful transfer, which uses
eight independent residents. The declared work starts after local run-queue
selection. It therefore compares the resident/run-transfer seam rather than
guessing internals of the production work-stealing deque.

## Common local-run work

| Candidate, 64 turns | Run lease acquire/release | Resident lookups | Pointer dereferences | Shared atomics | Shared locks | Queue operations | Recovery locks |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Current by-value control | 64 / 64 | 128 | 0 | 0 | 0 | 0 | 0 |
| Boxed-pointer lease | 64 / 64 | 64 | 64 | 0 | 0 | 0 | 0 |

The boxed lookup has one honest pointer dereference. Neither arm reaches a
shared grant cell, channel, notification, or recovery owner during local work.
Grant `Failed` and `Exhausted` controls also execute a subsequent turn with the
same local authority.

## Successful transfer work

The following covers eight complete accepted transfers:

| Candidate | Transfer lease acquire/release | Resident lookups | Shared atomics | Shared locks | Queue operations | Control/owner handoffs | Pointer handoffs | Pointer dereferences | Pointer moves | Declared resident extent | Notifications | First body/queue/heap touches | Recovery locks |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Current by-value | 8 / 8 | 16 | 96 | 16 | 40 | 16 / 40 | 0 | 0 | 0 | 11,136 B | 32 | 8 / 8 / 8 | 0 |
| Boxed-pointer lease | 8 / 8 | 8 | 96 | 16 | 40 | 16 / 40 | 40 | 16 | 8 | 0 B | 32 | 8 / 8 / 8 | 0 |

One transfer therefore performs the same declared grant, route, channel,
ingress, runnable, and first-touch work in both arms. The selected arm replaces
one 1,392-byte declared ownership movement with one resident-pointer move. It
also records every five pointer-owner handoffs: source slot to guard, guard to
outbound envelope, envelope to channel, channel to installer, and installer to
destination slot.

`declared_resident_extent_bytes_moved` is not a hardware byte counter and does
not claim that the compiler emitted one literal `memcpy`. It is the exact Rust
record extent crossing the modeled by-value ownership boundary.

## Failure and lifecycle result

The selected arm reaches these outcomes:

| Scenario | Final owner | Pointer moves | Pointer handoffs | Shared / recovery locks | Runnable publications | Drops |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Pre-send preparation refusal | source | 0 | 2 | 2 / 2 | 1 | 0 |
| Post-`InFlight` unwind | source | 2 | 2 | 2 / 2 | 1 | 0 |
| Queued channel payload teardown | source | 2 | 4 | 3 / 2 | 1 | 0 |
| Install failure | source | 2 | 5 | 4 / 2 | 1 | 0 |
| Terminal grant-protocol failure | source, grant disabled | 2 | 5 | 4 / 2 | 1 | 0 |
| Source endpoint close | destination | 1 | 5 | 3 / 1 | 1 | 0 |
| Destination endpoint close | source | 2 | 5 | 5 / 3 | 1 | 0 |
| Both endpoints close | recovery scheduler | 2 | 5 | 5 / 3 | 1 | 0 |
| Process close | none | 1 | 3 | 4 / 3 | 0 | 1 |
| VM teardown | none | 1 | 3 | 4 / 3 | 0 | 1 |

Source endpoint closure after flight does not kill an ordinary process: a live
destination can install it. Destination closure rolls back to a live source.
Simultaneous endpoint closure rehomes to an explicit third VM recovery
scheduler. Accepted-before-extraction destination closure cancels without
extracting. These are scheduler lifecycle events, not BEAM process exit.

A rollback is complete only after it retains the advanced exact route where
one exists, drains or classifies the ingress frontier, seats a live owner, and
publishes one runnable token. It does not stop in a cancelled transfer state.
Protocol failure publishes terminal grant `Failed`, then proves the recovered
resident still runs locally.

Only process close and VM teardown name terminal disposal authority. They
classify admitted ingress, transition the resident to `Dead`, and drop the box
once. Endpoint loss never drops it.

## Channel publication and notification

The real `dreamvm_resources::cross_sched::Sender::send` returns `()` and moves
the payload into `Vec::push`. It has no ordinary recoverable enqueue-error
result. The packet therefore separates:

1. preparation refusal before calling `send`, while the source guard owns the
   box;
2. unwind after `InFlight` publication and before `send`, where guard or
   outbound-envelope cleanup deposits the owner into recovery;
3. successful `send`, after which the channel and receiver vector own the
   envelope; and
4. receiver/vector teardown, where move-only envelope cleanup deposits the one
   owner.

Allocation failure may abort and is not modeled as a returned envelope.

`InFlight` publication deliberately precedes `send`. Every flight scenario
performs one empty destination drain in that gap. The destination retries or
polls later; it never treats grant phase or notification as proof that a
payload is queued. Duplicated notifications similarly carry no box, grant, or
install authority.

## Conservation invariants

For every deterministic scenario and bounded Loom execution:

```text
source slot
  + source guard
  + outbound envelope
  + channel
  + installer
  + destination or recovery-scheduler slot
  + recovery queue
  + terminal cleanup
  + successful resident drops
  = initial residents
```

The proof also requires:

- duplicate drops equal zero;
- run-lease acquisitions equal releases;
- transfer-lease acquisitions equal releases;
- a terminal resident never returns to a seated state;
- a terminal grant cell does not prevent local execution;
- route, demand, VM, PID, and directory identity match before authority moves;
- demand and route generations never wrap; and
- ingress reconciliation is set false when a box leaves a seated slot, becomes
  true only in the drain/reconcile step, and is asserted immediately before
  runnable publication.

## Bounded Loom proof

`loom_run_transfer_lease.rs` uses Loom atomics and mutexes plus the real
Loom-backed cross-scheduler `Channel`. The resident-location mutex is proof
scaffolding; it is not used to derive the deterministic work counts or proposed
as the production local-run layout.

Within a preemption bound of three, the model covers:

- runtime run lease versus accepted extraction and deferred process close;
- all five RA-6 quiescence failures;
- accepted-before-extraction destination close and exact cancellation;
- `InFlight` visibility before channel publication and duplicate notification;
- source endpoint close followed by destination install;
- destination and simultaneous endpoint close followed by rollback or rehome;
- post-flight panic unwind, channel-vector teardown, installer rejection, and
  terminal grant failure;
- process close and VM teardown racing extraction, publication, and send;
- foreign VM-domain capability rejection; and
- demand and route exhaustion with subsequent resident execution.

The process-close race proves that close cannot steal a box already owned by a
guard or channel. Cleanup waits for that owner to enter terminal recovery. No
interleaving resurrects a closed resident or drops it twice.

## Stable ingress and ordering boundary

The packet carries one `published`, `observed`, and `owner_epoch` frontier as a
bounded ordering control. Transfer owns none of the queued entries. Successful
install and recovery first advance `observed` to `published`, bind the exact
route epoch, and only then publish runnable work. Process close classifies the
same pending entries before resident disposal.

Production has more than this one frontier. Adoption must reconcile every
source activity generation, cross-scheduler control queue, migration-stable
arrival sequence, pending pre-handoff delivery, wake publication, timer or port
handoff, and other authority that can precede the migrated process's first
destination turn. The bounded control demonstrates the required ordering edge;
it does not claim those current mechanisms have already been collapsed.

## RA-2 fragment and RA-6 activation connection

RA-2 remains the sole authority for term graphs, fragment attachments,
manifests, binaries, resources, and literal-generation leases. Those owners are
roots reachable from `ResidentBody`. Transfer moves the containing resident
authority; it does not clone, integrate, or release a fragment. Endpoint close
therefore cannot retire term storage. Process close and VM teardown invoke RA-2
retirement through the one terminal resident owner.

RA-6 remains the sole authority for generated activation and reconstruction.
`ExecutionState` borrows the resident under the run lease. Before extraction,
native execution must reach an exact statepoint, publish every live root,
register, continuation, reduction, interrupt, and committed-effect phase, then
release activation. The transfer guard accepts only that quiescent predicate.
The destination installs published suspended state and cannot activate code
until route and ingress reconciliation completes. This proof does not create a
second root, activation, or statepoint meaning.

## Production deletion and safety prerequisites

Production integration must close these seams together:

1. **One physical resident**: replace separate process and task table ownership
   with one scheduler-local boxed owner without adding shared work to local
   send, receive, or run.
2. **Borrowing local lease**: map the Rust borrowing proof to scheduler slots,
   GC, native activation, yielding BIFs, close, and process inspection. Remote
   intent may set flags, but cannot obtain a mutable resident borrow.
3. **Move-only transport**: this prerequisite is complete for the current
   migration envelope. `CrossSchedSignal` no longer implements `Clone`,
   migration payloads expose no `clone_box` method, and the old panicking
   `MigratableProcess::clone_box` bridge is gone. A future combined resident
   envelope must preserve that move-only authority.
4. **Audited thread transfer**: current `MigratableProcess` has an unconditional
   local `unsafe impl Send`, justified by moving `Process` and `Task` together
   while raw `Term` is intentionally neither `Send` nor `Sync`. A persistent
   resident box is not automatically `Send`. Its certification must include
   run-lease exclusion, no non-`Send` yielding BIF, complete heap and RA-2 root
   ownership, native quiescence, and exact destination installation.
5. **ADR 0009 compliance**: if that certification remains unsafe, put it behind
   a per-crate feature gate with the required realistic benchmark evidence.
   Safe builds keep affected processes pinned unless a safe type-level transfer
   contract removes the unsafe boundary.
6. **Bounded recovery**: provide a non-failing preallocated or equivalent
   recovery owner. Do not allocate opportunistically or perform an arbitrary
   fallible channel send from `Drop`.
7. **All-frontier ordering**: map the bounded ingress control to every current
   arrival, source-control, wake, timer, port, and migration frontier before
   runnable publication.
8. **Endpoint lifecycle**: distinguish scheduler offline, process close, and VM
   teardown in production. Scheduler loss reroutes; only lifecycle authority
   disposes a process.
9. **Exact generation publication**: atomically bind demand, resident, route,
   directory, PID, and VM domain to extraction, recovery, and install. Every
   counter terminalizes before wrap.
10. **Production evidence**: add feature-off-zero-cost counters, real fixture
    ordering and exit coverage, fault injection, process-density measurement,
    and matched throughput only after the ownership mapping is complete.

The integration change must update ADR 0014 and ADR 0022, the scheduler and
resource crate contracts, migration and routing tests, and the unsafe review at
the same time. It must delete the old duplicate resident owners rather than
retaining a permanent bridge. References earlier in this tournament to
cloneable migration authority describe the historical transport seam; the
current envelope authority is move-only.

## Stop and reopen conditions

Reopen the selection if production mapping requires a shared resident lock or
atomic on local execution, cannot provide bounded recovery without allocation,
cannot make the real resident safely transferable under ADR 0009, needs a
global ordering fence, or makes scheduler endpoint loss observable as process
death. Otherwise the next work is an integrated RA-2/RA-6 vertical proof, not
more optimization of current by-value migration.
