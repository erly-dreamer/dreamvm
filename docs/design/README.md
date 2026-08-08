# Design

How DREAM is built, and why each subsystem is shaped the way it is. These pages
are for maintainers and contributors: they record mechanisms, tradeoffs, and
the evidence behind a structure.

The split from neighbouring trees:

- **[Decisions](../decisions/README.md)** record *what was decided* and why,
  and are immutable once accepted.
- **Design** records *the resulting mechanism* — how the thing works now.
- **[Crate scope docs](../crates/README.md)** record *one crate's contract*:
  what it owns and refuses.
- **[Plans](../plans/README.md)** record *sequencing* for work in flight.

## Status

Every page states its status near the top, because a directory listing cannot
tell a live architecture doc from a closed program:

| Status | Meaning |
| --- | --- |
| `Current` | Describes architecture as built. |
| `Selected` | Chosen design, implementation in flight; names the owning plan. |
| `Research` | Studied, not committed; names what would reopen it. |
| `Superseded by <ref>` | Replaced; kept readable. |
| `Closed` | Program finished or abandoned; outcome recorded. |

Pages under `archive/` are `Closed` or `Superseded`. Pages under `future/` are
`Research`.

## Start here

- [Architecture](architecture.md) — the crate map and layer tiers.
- [Runtime authority protocols](runtime-authority-protocols.md) — the target
  protocols for runtime-owned state.
- [Roadmap](roadmap.md) — the milestone arc.

## Subsystems

### [`scheduler/`](scheduler/)

Running processes: the run loop, multi-scheduler topology, migration, process
row layout, and the reduction cost model.

- [Concurrency and the run loop](scheduler/concurrency-run-loop.md)
- [Multi-scheduler runtime](scheduler/multi-scheduler-runtime.md)
- [Scheduler migration](scheduler/scheduler-migration.md)
- [Process row end state](scheduler/process-row-endstate.md)
- [Reduction cost model](scheduler/reduction-cost-model.md)
- [Scheduler decomposition](scheduler/sched-decomposition.md) and
  [environment decomposition](scheduler/scheduler-environment-decomposition.md)
  — crate-layout notes that belong inside the multi-scheduler design; folding
  them in is a pending cleanup.

### [`process/`](process/)

Process lifecycle and every frontier which can admit, wake, inspect, move, or
close a resident.

- [Process ingress and control frontier inventory](process/process-ingress-control-frontier-inventory.md)

### [`term/`](term/)

Term representation and memory: the build arena, the heap kernel migration,
cons arenas, and bit-level binary layout.

- [Term build arena](term/term-build-arena.md)
- [Term heap kernel migration](term/term-heap-kernel-migration.md)
- [C4 cons arena](term/c4-cons-arena.md)
- [Bit-level binary representation](term/bit-level-binary-representation.md)

### [`native/`](native/)

The Rust boundary: how native code enters the VM, what authority it gets, and
how it is described.

- [Native boundary substrate](native/native-boundary-substrate.md)
- [Native callback into BEAM](native/native-callback-into-beam.md)
- [Native module export](native/native-module-export.md)
- [Native process capability boundary](native/native-process-capability-boundary.md)
- [Native execution contract](native/native-execution-contract.md)
- [Native publication and binding frontier inventory](native/native-publication-frontier-inventory.md)
- [Native statepoint kernel](native/native-statepoint-kernel.md)
- [BIF authoring ergonomics](native/bif-authoring-ergonomics.md)
- [Rustler resource finalization](native/rustler-resource-finalization.md)

### [`jit/`](jit/)

Compilation and dispatch studies.

- [BEAMAsm architecture study](jit/beamasm-architecture-study.md) — a study of
  *OTP's* JIT, for comparison.
- [Threaded dispatch feasibility](jit/threaded-dispatch-feasibility.md)
- [Compiler observatory](jit/compiler-observatory.md)

### [`distribution/`](distribution/)

Clustering and code distribution.

- [Cluster atomic load](distribution/cluster-atomic-load.md)
- [Node substrate over process table](distribution/node-substrate-over-process-table.md)
- [Release handling and distributed applications](distribution/release-handling-and-dist-applications.md)

### [`observability/`](observability/)

What a running node exposes.

- [BEAM observability surface](observability/beam-observability-surface.md)
- [O4 introspection](observability/observability-o4-introspection.md)
- [Interactive Erlang shell](observability/interactive-erl-shell.md)

### [`otp-surface/`](otp-surface/)

Designs for specific OTP subsystems DREAM implements or hosts.

- [mnesia](otp-surface/mnesia.md)
- [os_mon](otp-surface/os-mon.md)
- [Native file front door](otp-surface/ka3-ka4-native-file-front-door.md)
- [Signal and message arrival ordering](otp-surface/signal-message-arrival-ordering.md)
- [Mailbox OOM resilience](otp-surface/mailbox-oom-resilience.md)

### [`testing/`](testing/)

How DREAM proves itself.

- [Testing experience](testing/testing-experience.md)
- [BEAM test veneer](testing/beam-test-veneer.md)
- [Remaining perf rigs](testing/remaining-perf-rigs.md)

### Other

- [Runtime replacement unsafe boundary inventory](runtime-unsafe-boundary-inventory.md)
  - the C0 deletion and recertification ledger for term, resident, generated
  code, executable-memory, and statepoint unsafe seams.
- [Rust LiveView](rust-liveview.md) — the Rust surface for Phoenix LiveView.

## [`future/`](future/)

Researched, not committed.

- [Checkpoint and restore](future/checkpoint-restore.md)

## [`archive/`](archive/)

Closed programs and superseded designs, kept because ADRs and later work cite
them.

- [Gate-2 JIT program](archive/gate2-jit-program.md) and
  [capability map](archive/gate2-capability-map.md) — the v0.6-era performance
  program. ADR 0023 dropped its bar and ADR 0024 shipped its outcome.
- [Overview](archive/overview.md) — the original statement of DREAM's layering
  intent, superseded by [concepts](../concepts/README.md) for readers and
  [architecture](architecture.md) for maintainers.
