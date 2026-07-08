# Scheduler pending-work index A/B, 2026-07-08

## Question

After the direct process-value scan cleanup, the `ring:run/2` profile still
showed slot-tail work discovering rare scheduler state by walking the process
table:

- spawn intents
- parked introspection requests
- async-BIF trap futures

OTP's process-info path is signal-driven: the requester sends a process signal,
and the target serves it from its signal queue. The scheduler does not
rediscover that request by scanning every process each slice. The next DREAM
move was to publish pending-work PIDs at mutation time and let slot drains
consume those candidate queues.

## Change

`ProcessTable` now owns a pending-work index for spawn intents, introspection,
and traps. Mutators publish the target PID when they install work:

- `set_spawn_intent`
- `push_pending_introspect`
- `install_pending_trap`

The scheduler drains published candidates, validates the process state, and
re-publishes work that remains pending, such as an async trap that returns
`Poll::Pending` or a spawn intent whose task already exists.

The interpreter also gates the local `serve_pending_introspect` call on the
target process actually having pending introspection.

## Setup

Baseline was the previous committed tip:

```text
a9d0b4bb fix(workspace): gate empty scheduler slot work
```

Both binaries were release `dreamvm-cli` builds. Important measurement note:
the runnable binary is produced by package `dreamvm-cli`, not package
`dreamvm`, even though the executable is named `dreamvm`.

Workload:

```bash
target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/ring.beam \
  'ring:run/2' 1000 50000
```

The workload printed `50` in every run.

## Runtime Result

Wall-clock, five shell-timed runs each:

```text
baseline: 0.234, 0.243, 0.232, 0.239, 0.238 s
current:  0.100, 0.100, 0.099, 0.101, 0.096 s
```

Median:

```text
baseline: 0.238 s
current:  0.100 s
speedup:  2.38x
```

## Hardware Counters

Counters were collected with:

```bash
perf stat -r 5 -e cycles,instructions,branches,branch-misses ...
```

Result:

```text
metric          baseline        current         delta
cycles        1,175,714,366    326,897,707    -72.2%
instructions  3,232,257,488    840,899,666    -74.0%
branches        618,458,702    147,964,269    -76.1%
branch misses       681,549        463,998    -31.9%
elapsed             0.247 s        0.099 s    -60.1%
```

This is a good example of why hardware counters are a better A/B signal than
wall time alone on the shared dev box. The first stale-binary timing pass looked
neutral, but the corrected binary plus counters made the instruction drop
unambiguous.

## Post-Change Profile

Corrected current profile:

```bash
perf record -F 999 -g -o /tmp/dreamvm-current-rebuilt-ring-pending-index.data \
  target/release/dreamvm run \
  crates/dreamvm-test-fixtures/fixtures/ring.beam \
  'ring:run/2' 1000 50000
```

Top flat rows:

```text
26.62%  Scheduler::run_one
 8.58%  Dispatcher::op_loop_rec
 8.53%  Dispatcher::run_slot
 3.54%  __vdso_clock_gettime
 2.79%  PriorityQueue::enqueue_front
 2.40%  Term::drop
 2.26%  ProcessTable::restore_wakeups_buffer
 2.23%  Term::clone
```

The previous `Vec::from_iter` rows from pending-work process scans disappear
from the top profile after rebuilding the correct binary.

## Judgment

This was the right scheduler move. It is both structurally closer to OTP's
signal-driven model and visibly faster on the message-passing workload that
exposed the issue.

The remaining shared scheduler row is now real slot machinery, not rare pending
state discovery. Follow-up should focus on the next visible `run_one` subcosts:
clock reads, enqueue-front lane work, and same-pid slot context reuse.
