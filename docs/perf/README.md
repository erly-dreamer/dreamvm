# DREAM performance

Start with [status](status.md) for numerical standing and missing coverage.
Performance remains incomplete until DREAM approaches its
[pre-C1/C3 reference](runs/pre-c1-c3-baseline-summary.md) across the original
benchmark basket. Use the coherent August 2 product with its retained counter
lowering, not incompatible per-row historical bests. Current pinned OTP is a
separate comparator and the semantic oracle.

[Performance stewardship](../stewardship/performance.md) defines comparison and
retention rules. [Recovery lessons](c1-c3-recovery-lessons.md) explain costs that
still matter; the [delivery plan](../plans/runtime-architecture-ceiling-removal.md)
and [performance plan](../plans/otp-performance-gap-closure.md) own unfinished
work. Source history retains retired prototypes and their construction history.

## Measure a complete consumer

Build an ordinary release executable before running performance scripts. Match
inputs, schedulers, features and output, then follow the
[quiet-host procedure](quiet-host-measurement.md). Include startup when it is
part of the original metric. Subsystem zero-work subtraction uses the same
command shape; it cannot replace whole-command reporting.

| Question | Maintained entry point |
| --- | --- |
| Compute and process work | `scripts/perf-throughput.sh` |
| Instructions and hardware counters | `scripts/perf-counters.sh` |
| Networking, codecs, timers, counters | `scripts/perf-subsystems.sh` |
| Daemon scheduler counts | `scripts/perf-daemon.sh` |
| Application latency and serving | `scripts/perf-app-latency.sh`, `scripts/perf-phoenix-liveview-load.sh` |
| Idle process memory | `scripts/perf-process-density.py` |
| Startup | `scripts/perf-cold-start.sh` |
| Internal AOT boundary and multi-VM loading | `scripts/perf-aot-generated.py`, `scripts/perf-aot-multivm.py` |
| Distribution round trips | `scripts/perf-dist-throughput.sh` |
| Public native service and codec calls | `just native-boundary-bench` |

Use exact fixed work and output checks. The `pingpong.escript` and
`gs_pingpong.escript` rigs under `scripts/perf-rigs/` report requested and
completed work; reject mismatches. The latter compares `call_infinity`,
`send_request`, and `call_default` without changing the callback or timed loop.
A zero-work run measures its own startup/control shape.

For Phoenix saturation, set `ROUNDTRIPS_PER_CLIENT` so both products complete
the same positive per-client work with zero errors. Duration-only saturation
compares capacity, not equal executed work. Optional runtime observers explain
work but perturb the runtime; use a separate feature-off product for headline
throughput. Set `DREAMVM_PERF_RUNTIME_JSON` to an absolute path outside the
repository and require a clean stop with one accounted snapshot per scheduler.

## Idle process memory

`just perf-process-density` runs the committed `spawn_idle.beam` at 10K and
100K. DREAM and pinned OTP both use one scheduler. One child supplies its own
zero-worker and parked-population snapshots; runtime order alternates across
paired blocks. The fixture verifies every admitted worker is waiting and
checks exact process-count deltas. This measures immediate post-spawn idle
residency, not post-purge or aged-idle shrink.

The harness bounds population, address space, resident usage and available
headroom, checks visible cgroup ancestors, and rejects swap/event/PSI pressure,
changing membership, or invalid counters. A cgroup namespace may hide limits
above its visible root; this is not an OS memory sandbox. A global deadline and
process-group cleanup bound failures. PSS depends on shared mappings in other
processes; prefer a quiet host and report private/anonymous memory as well.
RSS and HWM include residency and earlier peaks. A completed capacity ladder
establishes a lower bound, not a portable maximum.

```console
python3 scripts/perf-process-density.py --counts 0,10 --repetitions 1
python3 scripts/perf-process-density.py --counts 10000,100000 \
  --output "$HOME/dream-perf-work/process-density.json"
```

`just test-perf-process-density` checks the pure harness. The explicit
`just test-perf-process-density-integration` smoke starts both release runtimes.

## Keep useful findings once

Keep raw session captures in a working directory outside the repository. Commit
concise sanitized Markdown findings, commands, relevant settings and small
useful tables; check for host paths, identifiers and incidental environment
details. A decision does not require permanent raw receipts.

Keep a dated [run summary](runs/README.md) when its complete measurement is still
needed by a maintained claim. Record reusable negative lessons in the owning
[rejection note](rejected/README.md); avoid duplicating the same narrative in an
experiment and run diary. Keep [experiment notes](experiments/README.md) only
when they add a current design lesson or explain an unresolved comparison.
Correct or remove superseded notes rather than moving them to another archive.
[Unmeasured leads](investigate-later.md) do not substitute for the project backlog.

More focused methods live in [forensic playbook](forensic-playbook.md),
[subsystem measurements](subsystem-measurements.md),
[AOT measurement](aot-generated-measurement.md),
[multi-VM AOT measurement](aot-multivm-measurement.md), and the
[Rust SDK performance guide](../reference/rust-sdk/performance.md).
