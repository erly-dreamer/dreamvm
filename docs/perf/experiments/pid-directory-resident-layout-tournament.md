# PID-directory and resident-layout tournament

- **Lever**: Replace independent PID maps and by-value migration with a
  generation-stamped stable ingress directory and one scheduler-owned resident
  record.
- **Branch**: completed safe decision packet; its compiled feature, source, and
  example were deleted after selection.
- **Status**: production adopted exact stable ingress plus a scheduler-local
  boxed resident and rejected resident movement.
- **Current state**: `PidDirectory` joins fresh PID allocation, `+P`, exact
  generation-stamped arrival, liveness, and a nonwrapping route epoch.
  `ResidentStore` joins the boxed `Process`, execution kind, Task, and intrusive
  lane membership under one fixed-home scheduler owner and one `RunLease`.
  Production has no resident migration payload.
- **Hypothesis**: A sparse segmented directory can keep remote arrival stable
  while one local owner retains the ordinary send, receive, and run paths. A
  boxed combined resident can transfer by pointer without imposing a shared
  lease on every local operation.
- **Attribution target**: exact declared authority operations and Rust layout
  bytes over fixed logical work. No wall time, host-load test, or cgroup
  observation is part of this decision.
- **Safe/unsafe**: safe Rust only. The historical shadow packet changed no
  production behavior. The selected production Store remains safe Rust and
  fixed-home; the compiled movement candidates are deleted.

All 792-byte `Process` and 1,352-byte resident rows below are the historical
selection-time control. They predate the five binary virtual-heap policy words
and are not current-main layout claims. Production Store density tests own the
current source-size guards.

## Decision

The proof leader has two deliberately different ownership regions:

1. A VM-local, lazily segmented stable ingress directory owns route state and
   one `Arc<ArrivalCell>` per live PID. Remote senders use this region.
2. The current scheduler owns a local map entry containing the exact PID,
   directory generation, route generation, and
   `Box<ResidentBody { Process, Task }>`. Same-owner sends and run turns use
   only this region.

Migration transfers the box pointer and an exact route ticket. It does not
move the 1,352-byte resident body by value. The allocation keeps its virtual
address, but that fact does not imply warm destination caches or NUMA
placement. The packet therefore charges the destination's first body, queue,
and heap touches after every migration.

This candidate is not the minimum declared-byte layout. The stable leased cell
uses fewer declared bytes, but it puts shared lease and stable-owner access on
the same-owner send and receive/run paths. The split indexed layout duplicates
stable owners and pointer paths before the process, task, and register-bank
split has an accepted authority protocol. The selected layout wins on the
common local path and on migration work while preserving the existing complete
resident body.

Production maps the directory generation, queued-admission lifetime, local
ordering edge, PID exhaustion, boxed resident, and borrowing run lease. It does
not map the packet's resident transfer candidate.

## Retained evidence

The tables below preserve the deterministic packet's size, alignment, memory,
fixed-scenario, and aggregate-counter evidence. The compiled candidate was
deleted after selection, so this report is historical rather than a runnable
benchmark entry point. Its figures came from the recorded 64-bit Linux build
and are not current layout guards.

## Fixed logical work

Every candidate executes the same independent scenarios:

| Scenario | Units | Required result |
| --- | ---: | --- |
| Same-owner send | 64 | Messages admitted without changing residency |
| Remote send | 64 | Messages admitted through stable ingress and wake |
| Receive/run turn | 64 | Resident process and task remain one-owner |
| Migration | 8 | Exact record authority reaches the destination |
| Close/exit | 8 | Entries become dead, with intermediate reuse where declared |
| PID reuse | 8 | Old PID tickets are rejected after serial and directory advance |
| Stale route | 16 | Frozen current control repairs the unversioned home; generation-stamped candidates reject the old ticket |
| Sparse high-ID admission | 1 | Maximum 28-bit PID allocates one segment, not a dense prefix |

Each scenario starts with one independent `Active` entry and charges that
entry's admission and candidate-specific allocations. Aggregate allocation,
deallocation, admission, and reclamation counts therefore include scenario
setup. Every packet reports all declared logical units completed, leaves no
entry in `Moving`, and drains its lookup pins and admission reservations.

The counters name shadow primitives, not retired instructions. One declared
directory lookup, lock, atomic, queue operation, pointer hop, or cache-line
touch is counted once at its stated protocol boundary. Opaque `HashMap` and
`crossbeam_deque` internals are not expanded into guessed work. A remote
cache-line touch means the candidate accesses a line owned or mutated outside
the local scheduler in this model. It is not a hardware-counter sample.

`record_bytes_copied` is the byte extent of records moved by value at the
declared Rust ownership boundary. It does not claim that the compiler emitted
one literal `memcpy`. The current arm's nine movements carry a 1,352-byte
`Process + Task` extent, for 12,168 bytes total.

## Historical selection-time Rust layouts

The packet preserves the complete resident control measured when it selected
the target: `Process` was 792 bytes, `Task<LatencyPolicy>` was 560 bytes, and
the combined C-layout body was 1,352 bytes with no intervening size growth.
These rows are historical tournament evidence, not current-main layout guards.
The tournament does not split or shrink either record.

The production C3-D1 cell, extended by the first C3-D2 process-layer
precursor, measures 48 bytes with 8-byte alignment on 64-bit Linux. This is not
the 128-byte, 64-byte-aligned stable cell in the selected shadow candidate: the
target cell models the complete segmented authority, while the production
precursor contains directory generation,
lifecycle including `Moving`, an optional route, and a nonwrapping route epoch
behind an `RwLock`. The 48-byte measurement excludes the per-cell `Arc` control
block and allocation plus hash-map bucket and control bytes. It therefore
cannot replace the packet's 10K and 100K population rows or an RSS slope. The
precursor versus segmented layout remains an open production density packet.

Rows labelled `Current maps` below retain the deterministic pre-C3-D1 control
captured when the tournament selected its target. They are useful as the
comparison that motivated the selection, but they are not a fresh model of the
production precursor. Regenerating that control with complete `Arc`, hash-map,
allocator, and RSS costs is part of the open density packet.

| Declared layout | Size | Reported alignment |
| --- | ---: | ---: |
| `Process` | 792 B | packet does not report separately |
| `Task<LatencyPolicy>` | 560 B | packet does not report separately |
| `ResidentBodyLayout` | 1,352 B | 8 B |
| `InboxProducer` | 72 B | packet does not report separately |
| Current lifecycle key plus `Process` | 800 B | packet does not report separately |
| Current task key plus `Task` | 568 B | packet does not report separately |
| Current directory key, home, and producer handle | 24 B | packet does not report separately |
| Current empty map and shard handles | 328 B | packet does not report separately |
| 64-shard segmented table | 2,560 B | packet does not report separately |
| Segment-table entry | 16 B | packet does not report separately |
| Directory slot | 32 B | 8 B |
| 1,024-slot directory segment | 32,784 B | packet does not report separately |
| Stable arrival cell | 128 B | 64 B |
| Boxed resident local entry | 32 B | 8 B |
| Inline stable leased cell | 1,408 B | 64 B |
| Stable-cell local cache entry | 32 B | packet does not report separately |
| Split hot slot | 64 B | 8 B |
| 1,024-slot split hot segment | 65,552 B | packet does not report separately |
| Split resident index | 16 B | packet does not report separately |

The segmented candidates use 64 shards and 1,024 PID slots per allocated
segment. A dense population of 10,000 uses 10 segments and charges 240 slack
slots. A dense population of 100,000 uses 98 segments and charges 352 slack
slots. A single live process at PID id 268,435,455 allocates one segment and
charges 1,023 slack slots.

## Declared memory packet

These are exact sums of the Rust values listed by the packet. Every row
excludes allocator metadata, `Arc` control blocks, and local `HashMap` bucket
and control allocations. The captured control row is additionally only a
strict known lower bound because all three map bucket arrays are opaque. The
rows are therefore not total RSS estimates and are not mutually complete
heap-footprint comparisons.

### Dense component sums

| Population and candidate | Table | Segment index | Segments | Arrival cells | Resident index or entries | Resident bodies or cells | Known total |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 10K current maps, lower bound | 328 B | 0 B | 0 B | 720,000 B | 13,920,000 B | 0 B | 14,640,328 B |
| 10K segmented boxed | 2,560 B | 160 B | 327,840 B | 1,280,000 B | 320,000 B | 13,520,000 B | 15,450,560 B |
| 10K stable leased | 2,560 B | 160 B | 327,840 B | 0 B | 320,000 B | 14,080,000 B | 14,730,560 B |
| 10K split indexed | 2,560 B | 160 B | 655,520 B | 1,280,000 B | 160,000 B | 13,520,000 B | 15,618,240 B |
| 100K current maps, lower bound | 328 B | 0 B | 0 B | 7,200,000 B | 139,200,000 B | 0 B | 146,400,328 B |
| 100K segmented boxed | 2,560 B | 1,568 B | 3,212,832 B | 12,800,000 B | 3,200,000 B | 135,200,000 B | 154,416,960 B |
| 100K stable leased | 2,560 B | 1,568 B | 3,212,832 B | 0 B | 3,200,000 B | 140,800,000 B | 147,216,960 B |
| 100K split indexed | 2,560 B | 1,568 B | 6,424,096 B | 12,800,000 B | 1,600,000 B | 135,200,000 B | 156,028,224 B |

### Population summaries

| Candidate | 10K known total / ceil per active | 100K known total / ceil per active | Sparse maximum-ID total | Declared object allocations at 10K / 100K | Known-layout population under 1 GiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| Current maps, lower bound | 14,640,328 B / 1,465 B | 146,400,328 B / 1,465 B | 1,792 B | 10,000 / 100,000 | unknown |
| Segmented boxed | 15,450,560 B / 1,546 B | 154,416,960 B / 1,545 B | 36,872 B | 20,010 / 200,098 | 695,393 |
| Stable leased | 14,730,560 B / 1,474 B | 147,216,960 B / 1,473 B | 36,800 B | 10,010 / 100,098 | 729,411 |
| Split indexed | 15,618,240 B / 1,562 B | 156,028,224 B / 1,561 B | 69,624 B | 30,010 / 300,098 | 688,243 |

The final column is checked arithmetic over only `known_total_bytes` and a
1,073,741,824-byte budget. It is a declared-layout planning bound. It is not a
safe process capacity, an RSS forecast, or evidence that the host can sustain
that population. A safe-capacity claim would first need bounded allocator,
`Arc`, hash-table, heap, stack, message, code, runtime, and operating-system
costs plus a measured admission procedure.

The stable leased cell is the declared-byte winner among the three fully
specified candidates. That does not make it the protocol winner. Its shared
cell sits on operations that the selected candidate keeps scheduler-local.

## Aggregate authority work

### Lookup and synchronization work

| Candidate | Directory lookups | Shard lookups | Resident lookups | PID/directory-generation checks | Route-generation checks | Shared atomics | Shared locks |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Current maps | 170 | 179 | 420 | 123 | 0 | 503 | 286 |
| Segmented boxed | 106 | 115 | 137 | 251 | 178 | 339 | 195 |
| Stable leased | 106 | 115 | 128 | 251 | 178 | 549 | 195 |
| Split indexed | 106 | 115 | 128 | 251 | 178 | 485 | 195 |

The candidate rows deliberately perform more generation checks than the
captured pre-C3-D1 control. That arm checks exact PID id and serial where the
path has that identity and has neither directory nor route generation at these
boundaries. Production now has a directory generation and a process-layer route
epoch, but scheduler routing has not adopted the exact movement capability and
this historical arm has not been relabelled as a fresh production count. The
candidate checks are required authority work, not optional overhead hidden from
the comparison. Missing scheduler route-epoch validation remains a correctness
and design gap, not free work credited to the control.

### Locality and movement work

| Candidate | Local line touches | Remote line touches | Pointer hops | Resident-pointer moves | By-value resident extent | Stable-owner accesses |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Current maps | 330 | 297 | 192 | 0 | 12,168 B | 0 |
| Segmented boxed | 330 | 260 | 265 | 9 | 0 B | 0 |
| Stable leased | 330 | 388 | 256 | 9 | 0 B | 137 |
| Split indexed | 330 | 388 | 384 | 9 | 0 B | 210 |

The boxed candidate spends more pointer hops than the current arm, but it
removes by-value resident movement and avoids all stable-owner access. The
leased and split candidates turn ordinary execution into shared-cell traffic.

### Queue, warmup, and lifetime work

| Candidate | Queue ops | Wake ops | Alloc / free | Post-move body / queue / heap | Stale repairs / route rejects / PID rejects | Admissions | Reclaims |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Current maps | 354 | 73 | 24 / 16 | 9 / 9 / 9 | 16 / 0 / 8 | 87 | 15 |
| Segmented boxed | 354 | 73 | 47 / 32 | 9 / 9 / 9 | 0 / 16 / 8 | 87 | 15 |
| Stable leased | 354 | 73 | 24 / 16 | 9 / 9 / 9 | 0 / 16 / 8 | 87 | 15 |
| Split indexed | 354 | 73 | 70 / 48 | 9 / 9 / 9 | 0 / 16 / 8 | 87 | 15 |

The identical post-migration triples are intentional. A pointer-stable body is
not assumed cache-warm on its new scheduler. Likewise, retaining the source
allocation is not a NUMA-rehoming policy.

The historical current arm's stale-route classifications are repairs, not
generation rejections. Production scheduler routing still consults the latest
unversioned migration override and forwards work from the stale home. Its
compatibility adapter advances the process-layer route epoch with the home
update, but the scheduler does not consume the exact movement capability. The
candidate arms reject an old exact route ticket. The packet keeps these
outcomes separate so absent scheduler authority does not look like free
generation validation.

## Spine scenarios

Same-owner send is the decisive common-path distinction:

| Candidate, 64 sends | Resident lookups | Generation checks | Shared atomics | Remote line touches | Pointer hops | Stable-owner accesses | Queue ops |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Current maps | 256 | 64 | 64 | 64 | 0 | 0 | 64 |
| Segmented boxed | 64 | 64 | 0 | 0 | 64 | 0 | 64 |
| Stable leased | 64 | 64 | 64 | 64 | 64 | 64 | 64 |
| Split indexed | 64 | 64 | 64 | 64 | 128 | 64 | 64 |

The selected local map entry is authoritative only while its scheduler owns
the exact route generation. It reaches the target body and local inbox without
consulting the stable directory or publishing a wake. This claim requires the
ordered migration edge described under production prerequisites.

Migration exposes the ownership difference:

| Candidate, 8 moves | Directory / shard lookups | Resident lookups | Generation / route checks | Atomics / locks | Remote line touches | Pointer moves | By-value extent | Stable-owner accesses | First body / queue / heap touches |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Current maps | 8 / 16 | 32 | 16 / 0 | 48 / 40 | 8 | 0 | 10,816 B | 0 | 8 / 8 / 8 |
| Segmented boxed | 8 / 16 | 8 | 16 / 16 | 16 / 16 | 32 | 8 | 0 B | 0 | 8 / 8 / 8 |
| Stable leased | 8 / 16 | 0 | 16 / 16 | 32 / 16 | 32 | 8 | 0 B | 8 | 8 / 8 / 8 |
| Split indexed | 8 / 16 | 0 | 16 / 16 | 32 / 16 | 32 | 8 | 0 B | 16 | 8 / 8 / 8 |

The current arm carries the 1,352-byte resident extent eight times. The
selected arm transfers eight owning pointers. This is a Rust ownership-layout
claim, not an assembly or elapsed-time claim.

## Directory and route protocol

The candidate state machine is:

```text
Vacant(directory_generation)
  -> Active(pid id/serial, directory_generation, owner, route_generation)
  -> Moving(pid, directory_generation, source, destination,
            route_generation + 1)
  -> Active(pid, directory_generation, destination, route_generation)
  -> Closing(pid, directory_generation, terminal_owner, route_generation)
  -> Dead(pid, directory_generation)
  -> Vacant(directory_generation + 1)
```

`Active` may enter `Closing` directly. `Moving` may also enter `Closing`; the
source retains terminal ownership unless a completed transfer has already
made the destination active. `Closing` rejects new lookups and admissions.

A remote lookup pins the stable slot while it obtains an exact ticket. An
admission reservation is granted only while the slot is `Active` and all of
PID id, PID serial, directory generation, and route generation match. The
reservation moves into the queued arrival with the payload. Close can reject a
new reservation, but it cannot publish `Dead` while a lookup pin or admitted
arrival remains. Reclamation can publish `Vacant` only after `Dead` and after
both counts are zero.

Migration advances the route generation before transfer. An old lookup can no
longer reserve against the new route. An admission that already won still
owns its old-process lifetime through the stable arrival cell; its reservation
is released by delivery or exit cleanup, not by enqueue.

Reclamation advances both the directory generation and the public PID serial
before another occupant becomes `Active`. Directory-generation or PID-serial
overflow enters terminal `Exhausted`; exact public PID identity is never
reused. Route generation also refuses a migration that would wrap. Recovery
from exhaustion is a future VM lifecycle policy, not silent reuse.

The captured `Current maps` arm models the old wrapping `PidGenerator` serial
arithmetic. Production C3-D1 now terminalizes fresh identity allocation before
wrap and uses a nonwrapping directory generation. The first C3-D2 process-layer
precursor also declines movement before route-epoch wrap. Scheduler movement
adoption, reuse, and reclamation still must complete the target protocol before
it can claim the full stale-PID safety proof.

## Bounded Loom proof

`loom_pid_directory_reclamation.rs` mirrors the stable slot with a Loom mutex
and uses the real Loom-backed `dreamvm_resources::cross_sched::Channel` for
arrivals. The model keeps the reservation inside the queued arrival. This is
the lifetime edge that prevents a payload admitted before close from outliving
the old resident body or reaching a replacement.

Within a preemption bound of three, the model proves:

- lookup and reservation racing close either reject, or bind the admitted
  payload to old-process exit cleanup;
- `Closing -> Dead` waits for every pinned lookup and queued admission;
- a queued admission remains reserved while its resident is `Moving`, then
  settles only after destination activation;
- `Dead -> Vacant -> Active` advances serial and directory generation only
  after both lifetime counts drain;
- a lookup ticket captured before migration cannot reserve against the new
  route;
- migration racing close cannot finish after `Closing` and resurrect an active
  owner;
- directory-generation and PID-serial exhaustion publish terminal
  `Exhausted`; and
- route exhaustion refuses movement without wrapping or changing owner.

Run it with:

```console
RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources \
  --test loom_pid_directory_reclamation
```

That historical shadow model remains distinct from the production
process-layer `loom_pid_route_epoch.rs` proof. The latter covers exact route
epochs and newer-generation cleanup races without granting resident movement.

The model did not prove a physical atomic packing, real term ownership,
priority mailbox behavior, or NUMA placement. Production established its own
Store and run-lease proofs instead of promoting this shadow wholesale.

## Production disposition

Production maps the useful local ownership laws directly:

- one fixed-home `ResidentStore` entry owns the boxed body, execution kind,
  Task, and lane membership;
- one borrowing `RunLease` excludes concurrent activation, inspection,
  collection, and close;
- `PidDirectory` and exact arrival reservations protect routing, close, reuse,
  and admitted payload lifetime; and
- Store density guards measure the current resident shape rather than relying
  on the historical packet's byte rows.

Production rejects the movement half of the candidate. There is no recoverable
resident flight, destination installation, or resident `Send` authority. A
future proposal would need a fresh coordinated ADR and evidence tournament;
this completed report does not reopen that decision.
