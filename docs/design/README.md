# Design

How DREAM is built, and why each subsystem is shaped the way it is. These pages
are for maintainers and contributors: they record mechanisms, tradeoffs, and
the evidence behind a structure.

The split from neighbouring trees:

- **[Decisions](../decisions/README.md)** record judgments and evidence.
  Amend them when new consumers or measurements justify a better choice.
- **Design** records mechanisms and contracts, with current implementation
  distinguished from selected targets and research.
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

- [Architecture](architecture.md): the crate map and layer tiers.
- [Runtime operation costs](runtime-operation-costs.md): ordinary work and
  necessary ownership transitions.
- [Rust and BEAM process convergence](process/rust-beam-process-convergence.md):
  the selected one-process contract and native-home rules.
- [ProcessHome mailbox](process/process-home-mailbox.md): shared receive,
  cancellation, close, and the first mode-switch consumer.
- [Roadmap](roadmap.md): the milestone arc.

## Subsystems

### [`scheduler/`](scheduler/)

Running processes: the run loop, multi-scheduler topology, process
row layout, and the reduction cost model.

- [Concurrency and the run loop](scheduler/concurrency-run-loop.md)
- [Multi-scheduler runtime](scheduler/multi-scheduler-runtime.md)
- [Process row end state](scheduler/process-row-endstate.md)
- [Reduction cost model](scheduler/reduction-cost-model.md)

### [`process/`](process/)

Process lifecycle and same-pid Rust/BEAM convergence.

- [One process across Rust and BEAM](process/rust-beam-process-convergence.md)
- [ProcessHome receive and shared mailbox](process/process-home-mailbox.md)

### [`term/`](term/)

Term representation, allocation, roots, and bit-level binary layout in
`dreamvm-core-word` and `dreamvm-core-heap`.

- [Bit-level binary representation](term/bit-level-binary-representation.md)
- [Cold handle lifetime](term/cold-handle-lifetime.md): GC custody for resources and magic references

### [`native/`](native/)

The Rust boundary: how native code enters the VM, what authority it gets, and
how it is described.

- [Native boundary substrate](native/native-boundary-substrate.md)
- [Native callback into BEAM](native/native-callback-into-beam.md)
- [Native module export](native/native-module-export.md)
- [Native process capability boundary](native/native-process-capability-boundary.md)
- [Native execution contract](native/native-execution-contract.md)
- [AOT compilation and inspection](native/aot-compilation.md)
- [BIF authoring ergonomics](native/bif-authoring-ergonomics.md)
- [Rustler resource finalization](native/rustler-resource-finalization.md)
- [Dev hot reload](native/dev-hot-reload.md)

### [`jit/`](jit/)

Compilation and dispatch studies.

- [BEAMAsm architecture study](jit/beamasm-architecture-study.md): a study of
  *OTP's* JIT, for comparison.
- [Compiler observatory](jit/compiler-observatory.md)

### [`distribution/`](distribution/)

Clustering and code distribution.

- [Cluster atomic load](distribution/cluster-atomic-load.md)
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
- [Conformance harness](testing/conformance-harness.md)
- [Remaining perf rigs](testing/remaining-perf-rigs.md)

### Other

- [Rust LiveView](rust-liveview.md): the Rust surface for Phoenix LiveView.
- [Rust LiveView structural components](rust-liveview-structural-components.md): structural components for Rust LiveView.
- [Embedded asset sendfile](embedded-asset-sendfile.md): bundled asset `sendfile` architecture.
- [Boot archives and startup](boot-startup.md): current packaging choice and
  measurement contract.

## [`archive/`](archive/)

Closed programs and superseded designs kept for reference.

- [Overview](archive/overview.md): the original statement of DREAM's layering
  intent, superseded by [concepts](../concepts/README.md) for readers and
  [architecture](architecture.md) for maintainers.
