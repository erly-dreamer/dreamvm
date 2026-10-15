# Rust and mixed populations complete 100K, 2026-10-15

The original 10,000- and 100,000-process populations complete in both
Rust-only and mixed mode within the unchanged 300-second controller bound.
Every run reaches empty receiving, retires exactly its population of captures,
returns to one process inside the same live VM, and shuts down as `drained`.
Logical reclamation does not return RSS near baseline.

The [raw phase samples and identities](native-owner-service-integrated-population-2026-10-15.json)
retain the ordinary release SDK example from
`experiment/native-owner-service-integrated-population-20261015`.
Its default features are `beam`, `default` and `native-processes`. It installs
no CLI allocation-origin provider and enables no scoped term-control execution.
Source includes plain-process startup metadata separation, ordered host
operations, event-driven native service, receive-source revalidation and the
integrated upstream performance work. This is a combined-source observation,
not attribution to one of those changes.

## Method and completion

All workers acknowledge CPU holds; the integrator verifies no compiler or test
workload remains. The unchanged observer pins each child to CPU 2 and samples
each gated memory phase three times. The governor is `powersave` before and
after. Workers resume after all children finish. Binary, runner, observer,
toolchain, source, inputs and raw-file hashes accompany the phase records.

Mixed mode runs same-pid BEAM identity application in half the original Async
processes before they join the same pending receive. Each receiving marker has
the population plus one baseline process, zero occupied heap words, empty
mailboxes and zero capture drops. Reclamation has one process, zero occupied
heap words and the exact final capture count. Every child exits successfully
and is absent afterward.

| Population | Start UTC | Receiving UTC | Reclaimed UTC | Stopped UTC |
| --- | --- | --- | --- | --- |
| Rust 10,000 | 06:40:57 | 06:41:22 | 06:41:23 | 06:41:23 |
| Mixed 10,000 | 06:41:24 | 06:41:47 | 06:41:49 | 06:41:49 |
| Rust 100,000 | 06:41:49 | 06:45:53 | 06:46:36 | 06:46:36 |
| Mixed 100,000 | 06:46:36 | 06:50:24 | 06:51:08 | 06:51:09 |

The interval before receiving includes serial spawning, optional BEAM
activation, readiness and a public summary query for every process. The
reclamation interval includes quit publication, capture retirement and
live-process verification. Phase sampling and controller exchanges are also
included. These are wall-clock observations at second resolution, not isolated
admission throughput, CPU measurements or scheduler scaling results.

## Memory observations

All RSS samples within each phase agree. PSS samples agree except mixed
10,000 receiving, whose range is shown. Values are KiB.

| Population | Baseline RSS | Receiving RSS | Receiving PSS | Reclaimed RSS | Reclaimed PSS |
| --- | ---: | ---: | ---: | ---: | ---: |
| Rust 10,000 | 30,904 | 96,436 | 94,059 | 96,920 | 94,543 |
| Mixed 10,000 | 36,528 | 155,776 | 153,352-153,466 | 154,384 | 152,074 |
| Rust 100,000 | 30,728 | 654,500 | 652,086 | 635,936 | 633,522 |
| Mixed 100,000 | 36,568 | 1,203,568 | 1,201,124 | 1,183,028 | 1,180,584 |

Reclamation-phase RSS high-water marks are 115,716, 156,952, 895,952 and
1,205,432 KiB respectively. The sidecar retains baseline and phase details,
anonymous/private memory, thread counts and all samples. Occupied heap words
exclude other Rust allocations, retained capacity, allocator metadata and
binary backing. The post-peak observations establish logical owner release,
not complete physical shrink or an allocation leak diagnosis.

## Scope of the result

This closes the 100,000-process completion gap in the
[earlier owner-service observation](native-owner-service-population-2026-10-15.md)
and adds both mixed populations. One invocation per input is not an interleaved
timing comparison or proof of a small gain. The earlier 100,000-process attempt
also becomes load-contended, so it is not a matched scaling control.

The new observations do not qualify native-only builds, Fiber storage, Thread
pool density, queued/linked/monitored/supervised populations, active mixed-load
latency, or full allocation attribution. Historical benchmark recovery and
physical backing return remain separate requirements.
