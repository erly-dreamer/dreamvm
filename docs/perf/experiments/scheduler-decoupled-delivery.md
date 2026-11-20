# Scheduler decoupled-delivery experiment

This experiment tested ADR 0022's separation of message delivery from scheduler
placement. It records the scaling measurements and the instrumentation that
corrected the original root-cause analysis. The current runtime contract lives
in [ADR 0022](../../decisions/0022-decouple-delivery-from-scheduler-placement.md)
and the [`dreamvm-core-actor` crate documentation](../../crates/dreamvm-core-actor.md).

## Result

The observed steal-on wedges came from two migration completeness bugs: a lost
receive-after timer and delivery to a migrated-away process. They were not
caused by the delivery reorder originally proposed in ADR 0022. After both
fixes, the mnesia reproducer passed 48/48 at S=2 and S=4, the workspace suite
passed, and the provisioned multi-node serving and LiveView acceptance suites
passed. `steal_enabled` now defaults to on.

### Compute scaling

The workload used 16 independent CPU-bound worker process trees, with no
sockets, spawned on one scheduler. These are best-of-three release-build wall
times from a 32-core host:

| +S | Steal off | Steal on |
| --- | ---: | ---: |
| 1 | 12,283 ms | 12,373 ms |
| 2 | 12,287 ms | 6,713 ms (1.84x) |
| 4 | flat, workers pinned | 5,360 ms (2.31x) |
| 8 | not measured | 7,583 ms |

Stealing changed the flat S=1/S=2 curve into useful scaling through S=4. The
S=8 regression was later traced to shared `Arc<VmRegistries>` reference-count
traffic in a per-local-call trace gate, not migration churn. Borrowing the
counter removed that contention. A follow-up run measured 7,117 ms at S=1,
1,389 ms at S=4, 687 ms at S=8, and 478 ms at S=16.

## Root-cause correction

The initial hypothesis was that a process moving between schedulers could expose
two delivery paths and reorder one sender's stream. Instrumentation did not find
that failure in the mnesia reproducer. It found two different gaps.

### Receive-after timer migration

A timed receive stored its live timer-wheel entry on the owning scheduler while
the process retained only the reference and resume instruction. Migration moved
the process but left the wheel entry behind. The origin scheduler later expired
the timer with no resident process, while the destination had nothing to expire.
The process remained parked indefinitely.

The fix carries `receive_timeout_deadline` with the process. Packing a migration
cancels the origin entry, and installation re-arms the timer on the destination.
The `receive_after_timer_migrates_with_the_process` regression covers the
contract.

### Migrated-away delivery

After the timer fix, a zero-I/O save-pointer transition ring and a staged-producer
peek diagnosed the remaining straggler. The receiver's selective-receive state
was coherent, but the message it awaited had never reached either its deque or
producer.

The routing path had treated a pid's static `id % N` home as current residency.
When that static home was the sending scheduler but the process had migrated
away, the local direct push missed the absent process and silently dropped the
message. `InboxDirectory` now supplies the authoritative live residency. An
absent local target with a directory entry is staged through its stable producer
and its current scheduler is woken; no directory entry means the pid is dead and
the ordinary dead-pid no-op remains intact. The
`migrated_away_pure_home_here_reroutes_via_directory_not_drop` regression covers
this case.

## Validation

The corrected path was checked at several layers:

- The mnesia contended-transaction reproducer passed 48/48 at S=2 and S=4 with
  stealing enabled.
- The workspace suite passed, including node-substrate conformance and escript
  differential coverage.
- Provisioned serving acceptance passed with stealing enabled: `cluster` 11/11,
  `liveview_wire` 1/1, `liveview_deep_wire` 9/9, and `channels` 1/1.
- The `loom_decoupled_inbox` model checks concurrent enqueue, selective-receive
  save-pointer behavior, signal folding, kill preemption, migration residency
  changes, and stage-before-wake ordering.

Workspace tests alone were not sufficient for the default change: an earlier
cross-scheduler monitor-DOWN regression was visible only in the provisioned
Phoenix Presence acceptance path. Scheduler-default changes therefore retain
both the focused migration oracles and real serving acceptance as gates.

## Current delivery contract

Each process has a migration-stable `InboxProducer`. At N>1, `InboxDirectory`
maps every live pid to that producer and its current scheduler. Cross-scheduler
messages and signals are staged into the producer before a wake hint is posted.
A resident sender ingests staged entries before a direct push, preserving one
visibility order when the sender or receiver migrates. Migration republishes the
directory entry and ingests staged work on arrival.

The per-scheduler channel remains a control and wake transport; it is not the
message-ordering point. Migration requests, introspection, and code checks stay
there because they act on scheduler-owned state rather than a process inbox.

See the [multi-scheduler design](../../design/scheduler/multi-scheduler-runtime.md) for the
runtime composition and the [`dreamvm-core-exec` crate documentation](../../crates/dreamvm-core-exec.md)
for the maintained scheduler contract.
