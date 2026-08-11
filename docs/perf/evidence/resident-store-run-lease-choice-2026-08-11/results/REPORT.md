# Safe ResidentBox physical-choice report

This is scratch evidence outside the DREAM worktree. The prototype has no
production consumer. This report recommends an ADR amendment but does not make
or implement a durable project decision.

## Frozen boundary

The frozen inputs and exact commands are:

- `/home/devuser/dream-slot-2-disk/tmp/resident-choice-prototype/Cargo.toml`
- `/home/devuser/dream-slot-2-disk/tmp/resident-choice-prototype/src/main.rs`
- `/home/devuser/dream-slot-2-disk/tmp/resident-choice-prototype/run-evidence.sh`
- `/home/devuser/dream-slot-2-disk/tmp/resident-choice-prototype/run-evidence-100k.sh`

The source SHA-256 is
`5c6545b67f8697b13e6b149329b5077057bd754339ea94a4acc6e4950565bdaa`.
The release binary SHA-256 is
`0fd02c67cd8f6c4ac41865b27129c42740fbb44488cd5be37ffcf059fa6255e8`.
The host is an AMD Ryzen AI MAX+ 395. The compiler is Rust 1.95.0 and perf is
7.1.1. Commands pin CPU 0 and use `perf stat -x, -r 5`.

The release binary was built with:

```console
CARGO_TARGET_DIR=/home/devuser/dream-slot-2-disk/resident-choice-target \
  cargo build --release \
  --manifest-path /home/devuser/dream-slot-2-disk/tmp/resident-choice-prototype/Cargo.toml
```

The two scripts contain every evidence-execution command. Raw CSV, stdout,
stderr, environment, and validation outputs are retained beside this report.
The manifest is generated only after this report is frozen.

## What is compared

Both candidates use safe Rust, DREAM's packed `(id, serial)` u64 identity and
identity hasher, a 1,392-byte representative body, checked nonwrapping
prototype directory and lease generations, intrusive priority lanes, and one
owned `!Send` lease. B additionally generation-stamps arena slots.

Candidate A is:

```text
HashMap<LocalPidKey, ResidentSlot {
    body: Option<Box<Body>>,
    membership,
    prev: LocalPidKey,
    next: LocalPidKey,
}>
```

Candidate B is:

```text
HashMap<LocalPidKey, SlotId>
Vec<ResidentSlot {
    key: LocalPidKey,
    body: Option<Box<Body>>,
    membership,
    prev: SlotId,
    next: SlotId,
    slot_generation,
    free_next,
}>
```

The Vec may relocate its slots, but queue links are stable indices and every
body has its own Box. The lease borrows the whole store, never a map or arena
entry. Mid-slot insertions and rehash therefore run through lease methods while
the body remains owned and at a stable address.

The layouts on this target are:

| Item | A | B |
| --- | ---: | ---: |
| Membership | 32 B | 24 B |
| Resident slot | 56 B | 64 B |
| Map bucket tuple | 64 B | 16 B |
| Whole-store borrowing lease | 32 B | 32 B |

B duplicates the reverse local key and stores a slot generation in its arena.
That is the price of hash-free dequeue and direct indexed relink.

## Lease and failure law

`LeaseA<'store>` and `LeaseB<'store>` each own:

- `&'store mut ResidentStore`;
- `Option<Box<Body>>`; and
- a zero-sized `PhantomData<Rc<()>>` marker which makes the lease `!Send`.

No `Rc` is allocated or cloned, and the marker grants no ownership authority.
Lease A retains its local key and lease generation. Lease B retains its slot
id, slot generation, and lease generation.

The lease itself is non-cloneable. Every current peer operation, spawn,
rehash, link effect, and queue relink can be expressed as a method on
`&mut RunLease`. Other scheduler fields and immutable services are split
borrows. No current dispatcher, BIF future, Rust host, or fiber path needs to
move the lease into another future or thread.

Normal dispositions prevalidate the A key and lease marker or the B slot id,
slot generation, and lease marker, plus neighbors and exhaustion, while the
body remains armed. Any fallible allocation completes before the body is
disarmed. Only then do they take the Box into an allocation-free commit tail.
`Drop` of an armed lease restores the Box to the A key and lease generation or
the B slot id, slot generation, and lease generation as `RecoveryPending`,
without queue publication. The owner then consumes that state into one close
or restore.

The `panic` operation keeps the lease outside `catch_unwind` and proves that a
dispatch panic leaves the body owned for an explicit disposition. The
`abnormal` operation moves an armed lease into a panicking closure, proves its
destructor restores `RecoveryPending` during unwind, and then proves one owner
recovery publication. Both cases pass for A and B.

The prototype does not capture or validate the expected VM, PID, directory
generation, route generation, or lifecycle phase when it acquires a lease.
Production acquisition must join those checks to the A/B-proven physical
slot, membership, body, and recovery law. That integration remains a direct
switch proof obligation.

Production should use the same law. `RecoveryPending` is an exhaustive
membership state, not another owner or queue token. The scheduler checks that
no second lease is minted until the prior lease or recovery is consumed.

## Validation discipline

The key step is `1_103_515_247`, coprime to 10,000 and 100,000. A startup gcd
assertion proves that keyed workloads visit every resident before repeating.
Priority selection also includes cycle parity, so every resident changes lanes
on its next full-cycle visit rather than merely relinking within one lane.

Full-size validation runs are separate from perf runs. They exhaustively walk:

- every lane head, tail, previous, and next link;
- unique queue membership and exact final lane order;
- body presence and membership phase;
- A's complete resident map;
- B's index-to-slot and slot-to-index identity;
- B's complete free list and slot generations;
- close and same-key directory generations; and
- the final lease-generation frontier.

Perf commands set `PROTOTYPE_VALIDATE=0`, so candidate-specific validator work
does not contaminate counters. The same frozen binary produces both runs.

## Measurement semantics

The program's `elapsed_ns` starts after population construction and stops
immediately after the requested operation. The tables use the median of its
five perf repetitions as the isolated loop time.

Perf task clock, instructions, and cache misses cover the whole process:
population construction, the operation, layout and RSS output, checksum, and
destruction. Validation is excluded. Whole-process counters are useful because
the long loop dominates the 10-million-operation workloads, but they are not
claimed as transition-only counters. The rehash workload deliberately includes
the 10K population plus growth to 100K, and its counters have the largest setup
share. The perf counter columns below are the aggregate means emitted by
`perf stat -r 5`; only loop stdout and RSS are summarized by their medians.

## Density

Median resident-process RSS in KiB:

| Residents | A | B | B minus A |
| ---: | ---: | ---: | ---: |
| 10,000 | 16,704 | 16,912 | 208 |
| 100,000 | 146,536 | 147,804 | 1,268 |

At 100K the observed B premium is about 13.0 bytes per resident, about 0.93
percent of the 1,392-byte body. RSS includes allocator and process noise, so
the exact physical layout above is the stronger explanation: B trades a small
cold metadata premium for fewer hot identity-map probes.

That direct 100K construction reports `arena_capacity=100000`. The growth
workload ends with B at `arena_capacity=160000`, while A reports
`map_capacity=114688`. Untouched spare arena pages may not all appear in RSS,
but geometric Vec growth can materially exceed the exact-capacity premium.
Production therefore still needs a measured growth and reservation policy,
such as exact reservation, bounded chunking, or cold shrink, as an integrated
density gate. The RSS row is not a global bound on B's metadata cost.

## Single-owner results

B relative to A at 10K residents:

| Workload | Loop median | Whole task clock | Whole instructions | Whole cache misses |
| --- | ---: | ---: | ---: | ---: |
| Dequeue, run, release | -44.86% | -42.90% | -48.59% | +12.95% |
| Keyed withdraw, apply, exact restore | -46.15% | -45.73% | -49.34% | -48.14% |
| Keyed cross-priority relink | -32.68% | -32.92% | -39.53% | +0.18% |
| Close and same-key reuse | -20.40% | -20.55% | +4.59% | -27.73% |
| Grow 10K to 100K during lease | -2.40% | -5.31% | -6.16% | +4.15% |

B relative to A at 100K residents:

| Workload | Loop median | Whole task clock | Whole instructions | Whole cache misses |
| --- | ---: | ---: | ---: | ---: |
| Dequeue, run, release | -39.82% | -34.48% | -48.00% | -12.88% |
| Keyed withdraw, apply, exact restore | -41.45% | -38.48% | -48.80% | -21.11% |
| Keyed cross-priority relink | -40.62% | -39.46% | -39.09% | +17.32% |
| Close and same-key reuse | -31.65% | -31.13% | +6.79% | -71.35% |

Close is allocator and cache dominated: B executes more whole-process
instructions but is materially faster and misses far less at both tested
populations. Priority relink shows B's expected index-to-arena locality cost at
100K, but its loop time and instructions still improve substantially.

For a nonempty lane and an interior keyed target, the source-level identity-map
probe counts are exact:

| Workload | A | B |
| --- | ---: | ---: |
| Dequeue and release | 8 | 0 |
| Keyed withdraw and exact restore | 11 | 1 |
| Keyed withdraw and priority release | 9 | 1 |
| Close and same-key reuse | 11 | 3 |

For growth by `n` residents while one body is leased, A performs `8 + 3n`
identity-map probes and B performs `1 + n`. B pays one index-to-arena hop for a
keyed target. Both pay one body-pointer hop. Dequeue in B begins with a SlotId
and therefore pays neither the PID hash nor the index-to-arena keyed hop.

## Layer and execution mapping

The physical owner belongs in `dreamvm-sched`, layer 7. That crate is the only
current composition point which may name layer-6 `Process`, layer-7 `Task`, run
membership, native host drivers, and fiber attachments together.

`dreamvm-process`, layer 6, retains:

- `Process` and its mailbox, heap, flags, relationships, and lifecycle data;
- PID admission, directory, generation, and arrival semantics;
- `ProcessServices` and process semantic operations; and
- the lower semantic capability which scheduler-owned `ResidentOps` implements.

It must not name `Task`, run lanes, attachments, `ResidentStore`, or
`RunLease`. `DriveRustProcess::drive(&mut ProcessTable)` must direct-cut to the
semantic resident capability; otherwise Rust hosts retain raw table authority.

The legal execution matrix is logical: exactly one pending or active mode and
only the parked parent allowed for that active mode. A conforming physical enum
must keep the BEAM payload out of line, for example:

```text
ResidentExecution = PendingSpawn(PendingPlan)
                  | Active(ActiveExecution)

ActiveExecution = Taskless
                | Beam {
                      execution: Box<BeamExecution>,
                      parked_parent: Option<ParkedAttachment>,
                  }
                | Native(NativeExecution)

NativeExecution = Standalone(NativeContinuation)
                | RustHost(HostAttachmentKey)
                | Fiber(FiberAttachmentKey)

ParkedAttachment = RustHost(HostAttachmentKey)
                 | Fiber(FiberAttachmentKey)
```

This makes the current cases exact:

- ordinary BEAM is `Beam` with no parked attachment;
- lifecycle-only residents are `Taskless`;
- an active Rust host is `Native::RustHost`;
- a native-only fiber is `Native::Fiber`;
- a Rust host or fiber executing BEAM is `Beam` with that exact parked
  attachment; and
- `PendingPlan` declares one intended legal case without seating partial
  execution authority.

`BeamExecution` is an out-of-line payload, allocated only when BEAM execution
is attached. It owns the task, interpreter or generated continuation, register
and spill state, and code binding. The enum therefore does not make a
Rust-only resident pay a fixed BEAM payload. Cold BEAM physical storage may be
shed only through the semantic state-preserving protocol required by ADR 0045.

Specialized stores may retain opaque payloads by exact VM, PID, directory, and
attachment generation. During an active native turn the selected attachment is
extracted into the same lease so its driver can use semantic peer operations
without borrowing the store twice. The prototype does not model attachment
extraction. The production switch must prove exact-generation extraction,
single ownership while active, and `RecoveryPending` restoration or terminal
classification of the attachment together with its resident body under every
normal disposition and panic. It must also prove exact thread-home
finalization for thread-affine attachments during owner shutdown.

The existing unsafe-JIT fast-resume probe raw-reads `Pool::in_queue` and
`ProcessKernel::rust_hosts` while relying on their disjointness from current
slot borrows. Those facts become part of `ResidentStore`, which the new lease
borrows exclusively. The direct switch must therefore move membership and
attachment quiet facts into lease-owned `ProcessBifCtx::fast_resume_ctx_quiet`
and narrow the raw scheduler probe to disjoint I/O and environment facts. This
removes raw alias scope and adds no unsafe.

## Arrival frontier candidate remains open

The A/B prototype does not exercise ArrivalIngress concurrency, route movement,
park races, or wake failure. It cannot select that physical schema.

A coherent next candidate is one lazily installed `ArrivalIngress` whose
single staging mutex joins entries, checked accepted and observed frontiers,
and checked wake generation plus pending state. Append and accepted publication
must be one transaction with take and `taken_through`. Exhaustion is preflighted
before append. A move-only batch guard must requeue or terminally classify an
unobserved taken batch on unwind. A wake guard must make panic or Drop before
notification re-arm an exact durable prompt rather than leave pending wedged.
Movement must restamp that prompt to the new route before destination
publication. An N=1 off-thread first producer needs an exact owner route even
though the ordinary local path has no producer.

The ordinary current-owner path remains the required N=1 bypass: it validates
the target under `RunLease`, withdraws indexed membership if queued, and applies
directly without reading an ArrivalCell or shared line.

Before ADR selection, the candidate needs Loom and fault evidence for append,
take, batch Drop, wake-claim Drop, stale-route restamp, movement, park,
close, exhaustion, and N=1 lazy install. It also needs density and wake-cost
measurement. This report deliberately leaves the frontier open.

## ADR amendment recommendation

After independent review, amend ADR 0043 to:

1. Reject a lease which borrows a HashMap or arena entry across dispatch.
2. Select the safe indexed arena, candidate B, as the scheduler-local physical
   resident store.
3. Select one owned-Box, whole-store-borrowing, non-cloneable, `!Send`
   `RunLease` with `RecoveryPending` abnormal-drop restoration.
4. Pin the exhaustive logical active execution and parked attachment matrix
   above as the reading of ADRs 0043 and 0045, and require its physical BEAM
   execution payload to be allocated out of line and attached lazily.
5. Require the fast-resume probe direct cut in the same production switch.
6. Require the production switch to prove joined resident and attachment
   extraction, generation validation, panic recovery, thread-home
   finalization, and terminal conservation.
7. Record the measured density premium and hot-path result, including B's
   priority locality, close instruction tradeoffs, and open arena growth-policy
   density gate.
8. Keep accepted, observed, wake, and N=1 ArrivalIngress encoding open until
   the stated Loom, fault, route, and density packet passes.

Do not begin the production authority switch or edit the durable ADR before
this recommendation receives independent review.
