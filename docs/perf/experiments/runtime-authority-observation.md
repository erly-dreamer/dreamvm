# Runtime authority observation

- **Lever**: Measure process and scheduler structural work at its physical
  authority boundaries.
- **Branch**: landed with the RA-0 observer chunk.
- **Status**: landed.
- **Current state**: The nondefault `test-observability` feature exposes stopped
  snapshots from `ProcessTable`, `Scheduler`, `Pool`, and the shared
  `MigrationOverride`. Ordinary builds compile out the fields, record calls,
  and snapshot APIs.
- **Hypothesis**: Matched runtime packets can distinguish resident lookup
  pressure, residency repair, redundant wake work, and register-state extent
  without using wall time or proxy outcomes. Those structural denominators
  should identify which authority protocols are worth changing before a
  throughput tournament.
- **Sub-chunks**:
  - Observe immutable and mutable resident-map probes at `LocalPidMap`.
  - Observe override lookup, publication, replacement, and removal at
    `MigrationOverride`.
  - Observe activity-generation advances, accepted delivery stages, initial
    exact wakes, and classified reposts at `CrossSchedOutbox`.
  - Observe exact route classifications and their applied, reposted, buffered,
    or fail-closed actions at the scheduler inbox, plus queue-membership
    coalescing at `Pool`.
  - Observe schedule-boundary register extents and migration moves of the whole
    `Task` register bank.
- **Attribution target**: A later matched packet will sum stopped process and
  scheduler snapshots, take the shared activity and override snapshots once,
  and normalize the families by useful process slots or completed workload
  operations. This chunk deliberately adds no density harness or pass/fail
  threshold.
- **Risks**: Feature-on increments perturb the observed hot paths. The snapshot
  is attribution evidence, not a headline throughput leg. Shared override
  counters are atomic and must be read once after every scheduler stops;
  scheduler and table snapshots are plain-owner counters and must be merged only
  after their individual owners stop.
- **Dependencies / sequencing**: Runtime packet assembly follows this observer
  chunk. The packet must preserve the ownership rules above and must not merge
  the VM-shared override once per scheduler.
- **Safe/unsafe**: Safe Rust only. No production feature or unsafe alternative
  is introduced.
- **Result**: Current staged delivery carries a per-PID route epoch and exact
  producer observation. Stopped counters conserve accepted stages with initial
  wakes, classify every receiver re-resolution, and classify every nonterminal
  observation action. Exact-delivery saturation remains sticky through stopped
  snapshots and merges, and checked conservation returns no result after
  precision loss. Wake transport still has no final monotonic
  arrival-to-drain sequence frontier. Interpreter registers stay in the
  process-owned `Task::interp`; there is no scheduler-local dirty bank or
  register publication copy. The evidence names override operations, source
  activity generations, exact wake work, membership work, resident boundary
  extents, and whole-Task handoffs literally without fabricating the remaining
  protocol.
