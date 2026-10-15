# Native owner service completes 10K, 2026-10-15

The unchanged Rust-only 10,000-process population completes receiving,
capture retirement, reclamation inside the original live VM, and drained
shutdown. The 100,000-process attempt does not reach receiving inside the
original 300-second bound. Neither result qualifies lightweight density or
useful scheduler scaling.

The [phase observations, identities and diagnostic](native-owner-service-population-2026-10-15.json)
use a frozen ordinary release SDK example from
`experiment/native-owner-service-population-20261015`. The default composition
has `beam`, `default` and `native-processes`, without scoped term-control
execution or the CLI allocation-origin provider. Source includes resident-owned
native service, startup metadata and the integrated interop consumers.

## Complete 10,000-process observation

All workers acknowledge CPU holds; the integrator verifies no compiler or test
workload remains. The unchanged observer pins the example to CPU 2, retains its
300-second bound and samples each gated phase three times. Powersave is
observed before the run. These phase timestamps are an observation, not a
statistically qualified speed comparison.

| Phase | UTC marker | Live processes | Occupied heap words | Capture drops | RSS, KiB | PSS, KiB |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Baseline | 05:27:40 | 1 | 0 | 0 | 30,504 | 28,231 |
| Rust receiving | 05:28:27 | 10,001 | 90,000 | 0 | 279,944 | 277,593 |
| Reclaimed, same live VM | 05:28:44 | 1 | 0 | 10,000 | 279,752 | 277,401 |
| Stopped | 05:28:44 | Not sampled | Not sampled | 10,000 | Not sampled | Not sampled |

Every sampled mailbox is empty. All three RSS/PSS readings within each sampled
phase agree. Final shutdown reports `drained`, the child exits successfully,
and no child remains. Admission takes approximately 47 seconds between markers;
retirement and live-VM reclamation take another 17 seconds. Phase observation
and sampling are included in those intervals.

This closes the completion gap in the
[earlier bounded population observation](native-host-signal-selection-2026-10-15.md)
for this input. It is a different source with startup and interop changes, not
a matched A/B speed result. Occupied heap words exclude other Rust allocations
and retained capacity. Logical reclamation and exact capture drops do not prove
physical backing returned to the OS; RSS remains near its receiving level.
The new startup dictionary allocation scope is under investigation separately.

## Bounded 100,000-process attempt

The same binary starts the original Rust-only 100,000-process input at 05:29:35
UTC. It records baseline, then times out waiting for `rust_receiving` at
05:34:35. The controller kills and reaps the child; no child remains. There is
no receiving footprint, final capture count, reclamation or drained-shutdown
proof at this scale.

Workers resume partway through this attempt at the user's request. Its later
observations are load-contended, so the timeout is not a complete quiet-host
scaling measurement. The original bound and input remain unchanged. No mixed
10,000- or 100,000-process result is supplied by this record.

## Admission diagnostic

A separate original 10,000-process invocation is deliberately interrupted after
a five-second user-cycle profile. Baseline is the only phase before and after
the capture, placing the samples in admission. The controller and child are
reaped. This diagnostic is load-contended and supplies no timing comparison.

At 199 Hz with 16 KiB DWARF stack captures, perf records 585 samples and no lost
samples. Flat self shares include ArcSwap debt-list access (40.90 percent),
`drain_host_ops` (13.39 percent), `drain_spawn_child_requests` (11.65 percent),
PID local-part decoding (7.79 percent), and whole-host receive-continuation
discovery (2.90 percent). These shares do not isolate ArcSwap's callers or
justify a cached authority. Audit repeated whole-host discovery through its
complete operation owner before adding another physical policy.
