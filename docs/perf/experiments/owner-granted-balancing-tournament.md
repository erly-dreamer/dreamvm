# Owner-granted scheduler balancing tournament

- **Lever**: Replace thief-selected runnable tokens with coalesced idle demand
  and owner-selected whole-record grants.
- **Branch**: retained as a completed decision packet.
- **Status**: selected for a bounded proof; its executable shadow kernel was
  deleted after the production victim-token path was removed.
- **Current state**: Production keeps residents on their admission home. No
  sibling can remove another owner's queue token. The later owner-granted path
  must move one joined boxed resident.
- **Hypothesis**: Letting the current record owner choose one eligible process
  for known idle capacity should reduce queue repair, whole-record movement,
  and harmful migration without adding process-resident state.
- **Attribution target**: Exact operations in a deterministic shadow packet,
  followed by production counters and matched throughput only after the
  authority mapping is complete.
- **Safe/unsafe**: Safe Rust only. The shadow packet changes no production
  scheduler, PID, process, delivery, or migration state.

## Decision

The generation-stamped reservation protocol is the proof leader. An idle
destination publishes one coalesced demand generation outside the ordinary
process signal stream. A source owner offers that generation, the destination
performs its final drain and accepts, and the source rechecks record eligibility
before transferring anything. The cell phase, source, and generation carry
authority. Notifications only prompt polling.

The one-phase direct owner grant remains a useful lower-coordination control.
It does less control work, but a destination that becomes busy after the claim
can receive and return a complete record. The reservation handshake prevents
that stale movement. The selected protocol therefore spends additional owner
polls and control transitions to keep the movement boundary exact.

This is a protocol selection, not permission to replace the current scheduler.
The initial resources-side Loom model deliberately serializes record locations
under a mutex while production has separate owner-held `Process` and `Task`
records. The follow-on
[owner/run-transfer lease tournament](run-transfer-lease-tournament.md) closes
that bounded shadow gap with a borrowing local run lease, recoverable source
guard, and one move-only boxed resident. Production adoption still requires the
physical storage, ingress, transport, and thread-transfer mappings named there.

## Fixed-work packet

The table below is the durable result of the deleted executable packet. Git
history retains its source when reproducing the historical comparison is
necessary. Current production evidence belongs to the local-only resident and
later joined-transfer suites, not to a dormant second scheduler model.

It evaluates the no-migration control, current victim-token path, direct owner
grant, and reserved owner grant over these fixed scenarios:

- nonparallel request/response work that should remain local;
- independent parallel compute fanout;
- one eligible fresh child among unrelated records;
- one recently communicating record that should remain local;
- simultaneous same-NUMA and cross-NUMA idle demand;
- no eligible record; and
- destination cancellation racing a grant.

Every packet completes the same declared logical work, conserves the initial
record set, and reconciles record handoffs with physical record movements.
Counts are exact for the declared shadow primitives and do not depend on host
load. They are not measured wall time and do not pretend to expose hidden
operations inside `crossbeam_deque`.

For the current arm, one modeled lane-depth or pop boundary is one queue touch
and one shared atomic boundary. Channel send and drain, activity generation,
migration-override publication, record removal, and destination enqueue mirror
the explicit production boundaries. Opaque deque internals are intentionally
not expanded into guessed atomics. The owner arms similarly count every
declared demand-cell load or compare-exchange, owner scan, channel operation,
record move, and notification.

### Aggregate result

The following totals cover all fixed scenarios:

| Candidate | Demand pub/coalesce | Complete/cancel | Owner polls | Locks | Atomics | Queue touches | Control/record handoffs | Total handoffs | Record moves | Notifications | Stale | Rejects | Useful/harmful |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| No migration | 0/0 | 0/0 | 0 | 0 | 0 | 0 | 0/0 | 0 | 0 | 0 | 0 | 0 | 0/0 |
| Current victim token | 0/0 | 0/0 | 8 | 65 | 141 | 61 | 18/16 | 34 | 16 | 24 | 0 | 2 | 8/8 |
| Direct owner grant | 10/10 | 6/4 | 9 | 24 | 113 | 30 | 21/8 | 29 | 8 | 22 | 1 | 7 | 6/1 |
| Reserved owner grant | 10/10 | 6/4 | 15 | 18 | 128 | 32 | 27/6 | 33 | 6 | 33 | 1 | 7 | 6/0 |

Against the current arm, the selected protocol adds nine control handoffs and
seven owner polls, while removing one total handoff, 13 atomic boundaries, 47
locks, 29 queue touches, and ten whole-record movements. It makes six useful
moves and no harmful moves. The current arm makes eight of each, but its extra
fanout moves reach fewer independent homes as described below. The direct arm
is cheaper in control work than the selected arm, but its stale race makes one
harmful outward movement followed by one unclassified physical return. That
return is counted as a second record movement, not mislabeled as a second
policy decision.

### Scenario result

Each cell below is `useful/harmful` whole-record migrations:

| Scenario | Current victim token | Direct owner grant | Reserved owner grant |
| --- | ---: | ---: | ---: |
| Nonparallel request/response | 0/2 | 0/0 | 0/0 |
| Parallel compute fanout | 6/0 | 3/0 | 3/0 |
| Fresh child | 1/1 | 1/0 | 1/0 |
| Recent IPC affinity | 1/1 | 1/0 | 1/0 |
| Same-NUMA preference | 0/2 | 1/0 | 1/0 |
| No eligible work | 0/0 | 0/0 | 0/0 |
| Stale destination | 0/2 | 0/1 | 0/0 |

The current fanout arm moves six records but reaches only three independent
homes. Its first thief takes half of the source backlog and its second takes
half of what remains. The source then reaches the minimum-victim threshold
before the third idle scheduler can receive work. Owner grant sends one record
to each of the three declared idle destinations, so three moves reach all four
homes including the source. More current movement is therefore not more useful
parallel placement in this scenario.

The no-migration arm is a conservation and overhead control. It does not claim
that leaving parallel work on one home is a useful production policy.

## Exact memory boundary

The packet reports balancing-specific Rust payload sizes at four schedulers.
Allocator metadata, `Arc` control blocks, and queue or notification storage
shared with unrelated scheduler work are outside this boundary.

| Candidate | Local inline | Peer buffers | Attributable shared cell | Total per scheduler | Per process |
| --- | ---: | ---: | ---: | ---: | ---: |
| No migration | 0 B | 0 B | 0 B | 0 B | 0 B |
| Current victim token | 64 B | 224 B | 0 B | 288 B | 0 B |
| Direct owner grant | 24 B | 0 B | 128 B | 152 B | 0 B |
| Reserved owner grant | 24 B | 0 B | 128 B | 152 B | 0 B |

The owner-grant inline value is a 16-byte `Arc` slice handle plus an 8-byte
poll cursor. Each scheduler is attributed one 128-byte aligned demand cell.
The table is VM-local: twenty independent DREAM VMs have twenty independent
cell tables and no shared balancing authority. Demand publication itself adds
zero process-resident bytes.

Recent-IPC affinity in this packet is an input annotation, not an implemented
observation source. Production must select and measure a bounded source for
that evidence. A scheduler-local sketch may retain the zero per-process tax; a
new process field would not. The packet makes no memory claim for that future
policy input.

## Candidate ticket layout

The candidate requires a lock-free `AtomicU64` for each cell. The proof module
only checks `target_has_atomic = "64"`, which establishes compiler-target
support for these operations but does not prove the lock-free property.
Production adoption must establish that property for every supported target.
The packed state is:

| Bits | Field |
| --- | --- |
| 0 through 3 | phase |
| 4 through 13 | source scheduler |
| 14 through 63 | generation |

The ten source bits follow the existing configuration maximum of 1,024
schedulers. Values 0 through 1,023 represent every scheduler home. No extra
sentinel is required because source bits are meaningful only in `Offered`,
`Accepted`, `InFlight`, and `ClosingInFlight` phases. The four-bit phase field
reserves invalid encodings for fail-closed detection. The remaining 50 bits
permit generations 0 through 1,125,899,906,842,623.

An operation that would increment the final generation must publish terminal
`Exhausted` instead. It must never wrap and reuse a ticket. The proof establishes
terminal exhaustion only. Recovery is a separate policy decision: disabling
balancing for the exhausted destination, replacing the cell under proven
VM-wide quiescence, or restarting the VM are possible choices, but none is
selected by this experiment. A future target without 64-bit atomics must reject
this implementation and reopen the physical layout.

## Selected transition protocol

The selected happy path moves through these ordered transitions:

1. The destination performs a tail drain and publishes `Idle -> Demand`.
2. A source polls the VM-local cells, chooses an eligible local record, and
   wins `Demand -> Offered` for its exact source and generation.
3. The destination performs another tail drain and publishes
   `Offered -> Accepted`.
4. The source rechecks eligibility under owner authority, publishes
   `Accepted -> InFlight`, and packs one record.
5. The destination drains the exact grant and publishes
   `InFlight -> Idle(g + 1)` or terminal `Exhausted`.

A repeated idle publication on the same open generation coalesces. Local work
found by the destination's final drain cancels `Demand`, `Offered`, or
`Accepted` before flight. Competing source owners race only for the exact
`Demand` generation; one compare-exchange can win. After acceptance, the source
must recheck all migration eligibility while it still owns the record. An
eligibility loss cancels without movement.

Permanent shutdown may close `Demand`, `Offered`, or `Accepted` directly.
In particular, `Accepted -> Closed` beats a racing source
`Accepted -> InFlight`; the source then retains or restores its candidate
because it never published transfer authority. `ClosingInFlight` is reachable
only after the source has published `InFlight`. The later move-only cleanup
authority selects either `ClosingInFlight -> Idle(g + 1)` for reusable
process-close cleanup or `ClosingInFlight -> Closed` for terminal VM or table
cleanup. The packed cell validates the phase, source, and generation only. It
does not choose cleanup ownership or move a record.

Notifications do not authorize any transition. A missed, duplicated, or stale
notification can only delay a state poll. The destination repeats the relevant
publication and queue checks immediately before parking, so visible demand or
new work cannot be hidden behind a consumed Boolean wake.

## Bounded Loom proof

`loom_owner_grant.rs` uses Loom atomics and mutexes plus the real Loom-backed
`dreamvm_resources::cross_sched::Channel`. Its reduced source field and tiny
generation maximum make state exploration finite; they model the selected
transitions, not the candidate's physical 64-bit packing.

The model covers:

- producer publication and drain-before-park notification;
- two competing source owners for one demand generation;
- destination cancellation after `Offered` and before acceptance;
- source eligibility loss after `Accepted` and before flight;
- source and destination close racing an accepted transfer;
- duplicate notification for an old grant; and
- terminal generation exhaustion with refusal of old and final tickets.

The record-location mutex serializes every transition into and out of the
channel-owned grant. The grant owns the record in transit, and an exact
in-transit count reconciles channel drain. Within the bound, an `Accepted` or
`InFlight` close race leaves exactly one record owner and one drain authority.
Stale grants are classified but cannot create authority. Run with:

```console
RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources \
  --test loom_owner_grant
```

## Production prerequisites

The selected protocol and its follow-on run-transfer proof are ready for a
production ownership design, not a scheduler patch. Production adoption must
first define:

- which concrete source run lease protects candidate selection, final
  eligibility recheck, and removal of both `Process` and `Task`;
- how `Accepted -> InFlight` and physical record extraction form one recoverable
  transfer operation if packing, channel publication, panic containment, or
  shutdown intervenes;
- which side owns drain or disposal after source close, destination close, or
  simultaneous VM teardown, without a global record-location mutex;
- how an exact generation is attached to the existing migration payload and
  validated before installation;
- how fresh-child and recent-IPC evidence is obtained without adding an
  unmeasured hot-path or per-process memory tax; and
- how bounded scanning behaves with hundreds of schedulers and simultaneous
  demand cells.

The run-transfer packet answers the first three items for a safe bounded shadow
and proves that accepted cancellation, endpoint loss, channel teardown, install
failure, process close, and VM teardown retain one resident owner. Its recovery
coordinator is deliberately not a production design, and its one ingress
frontier does not replace the full set of current source/control ordering
frontiers.

Only then should an implementation run the existing migration, routing,
delivery, fairness, serving, and scheduler-online correctness suites, followed
by matched production counters. Wall-clock throughput is a later selection
gate, not evidence supplied by this shadow packet.

## Policy scope and reopening conditions

The policy leader combines fresh-child preference, a soft recent-IPC cooldown,
and same-NUMA destination preference with fallback. It retains every existing
hard eligibility rule. A soft hint may be bypassed when sustained imbalance
shows that locality is worse than leaving capacity idle.

The tournament rejects these combinations from the next proof:

- thief selection followed by owner grant, which pays both selection paths;
- blind owner push, which has no current idle-capacity authority;
- permanent affinity pinning based on recent IPC;
- hard NUMA exclusion that can strand idle capacity; and
- unconditional round-robin fresh-child placement.

Periodic all-busy imbalance is a distinct push problem because no idle
destination can publish demand. Offline-scheduler evacuation is a lifecycle
operation, not an idle-balancing tournament. Both retain the existing path and
must be measured separately. Reopen owner push when all schedulers remain busy,
and reopen the physical policy if production contention, topology size, or a
concrete lease mapping invalidates the shadow result.
