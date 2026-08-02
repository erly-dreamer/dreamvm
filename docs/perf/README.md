# DREAM performance

This directory contains the measurements, benchmark rigs, and experiment notes
used to improve DREAM without weakening BEAM compatibility or scheduler
fairness.

Start with [status.md](status.md) for the current measured comparison with the
pinned OTP release. The performance target and unsafe-code rules live in the
[performance stewardship guide](../stewardship/performance-bar.md), ADR 0023,
ADR 0009, and ADR 0021.

## Run the main measurements

Build a release executable before running performance scripts:

```console
cargo build --release -p dreamvm-cli
```

The maintained entry points are:

- `scripts/perf-throughput.sh` for compute and process microbenchmarks;
- `scripts/perf-counters.sh` for instruction and hardware-counter comparisons;
- `scripts/perf-subsystems.sh` for networking, codecs, timers, and counters;
- `scripts/perf_bitmatch_walk.py` for a tier-proven, walk-only comparison of
  `jit_bitmatch:sum32/2` in the interpreter and live JIT;
- `scripts/perf-daemon.sh` for scheduler-count comparisons through the daemon
  path;
- `scripts/perf-app-latency.sh` and
  `scripts/perf-phoenix-liveview-load.sh` for application workloads;
- `scripts/perf-spawn-rss.sh` for process memory;
- `scripts/perf-cold-start.sh` for startup;
- `scripts/perf-aot-generated.py` for the private generated-executable AOT
  boundary;
- `scripts/perf-aot-multivm.py` for generated AOT loading and JIT ownership
  across several embedded VMs in one process; and
- `scripts/perf-dist-throughput.sh` for distribution round trips.

`just native-boundary-bench` measures codec and resident native-service calls
through the public Rust facade. The boundary and interpretation are described
in [the Rust interop performance guide](../rust-interop/15-performance.md).
Maintainers investigating default native-function costs can collect physical-
work evidence with the fail-closed
[advisory native-cost measurement](native-cost-calibration.md) runbook. That
evidence does not derive reductions or change runtime costs. The
[NIF ergonomics and cost plan](../plans/nif-ergonomics-and-cost.md) records the
current pause boundary. Startup work is sequenced in the
[boot performance plan](../plans/boot-performance.md).

Wall-clock comparisons must run on a quiet host and alternate DREAM and OTP
samples. Cross-VM counter comparisons must use matched scheduler settings and
subtract each VM's boot cost. [Quiet-host measurement](quiet-host-measurement.md)
and [the ideal-code study](ideal/README.md) describe the exact procedure.
The fixed-work `pingpong.escript` message rig emits one stable record in this
form:

```text
schema=dreamvm-perf-v1 workload=pingpong requested=N completed=N elapsed_ms=T
```

The `gs_pingpong.escript` rig is an exact client-protocol ladder over one
unchanged `gen_server` callback and timed loop:

```console
docs/perf/rigs/gs_pingpong.escript call_infinity N
docs/perf/rigs/gs_pingpong.escript send_request N
docs/perf/rigs/gs_pingpong.escript call_default N
```

`call_infinity` uses `gen_server:call/3` with `infinity`.
`send_request` pairs `gen_server:send_request/2` with
`gen_server:wait_response/2` at `infinity`. `call_default` uses the finite
default timeout through `gen_server:call/2`. Their workload fields are
`gs_pingpong_call_infinity`, `gs_pingpong_send_request`, and
`gs_pingpong_call_default`, respectively. Every mode accepts `N = 0`, so
counter measurements can subtract the same start, state-read, stop, and output
control from the scaled run.

Both message rigs select one scheduler through their escript emulator
directive and fail unless `erlang:system_info(schedulers)` confirms that live
count. Harnesses must reject a sample unless `requested` and `completed` are
equal; `elapsed_ms` retains the same timed workload boundary across all modes.
The retained X, Y, and other root attribution is recorded in
[process GC root composition](runs/process-gc-root-composition-2026-08-02.md).
The representation-safe follow-up and retain decision are in
[process GC immediate-root filtering](runs/process-gc-immediate-root-filter-2026-08-02.md).
For Phoenix saturation attribution, set `ROUNDTRIPS_PER_CLIENT` on
`scripts/perf-phoenix-liveview-load.sh`. The harness then requires the same
positive per-client completion count and zero errors on both VMs instead of
comparing unequal work from a duration-bounded run.
An observer-enabled fixed-work run also sets an absolute stopped-run output:

```console
DREAMVM_PERF_RUNTIME_JSON=/var/tmp/dream-runtime-observation.json \
  MODE=saturation SCHEDULERS=4 CLIENTS=32 PIPELINE=8 \
  ROUNDTRIPS_PER_CLIENT=100 \
  scripts/perf-phoenix-liveview-load.sh
```

When the script builds the assembled host, the output selector enables and
forwards the nondefault runtime observer feature. The run is rejected unless
the daemon stops cleanly and the report contains one accounted snapshot for
every scheduler. The deterministic packet joins fast-resume decisions,
productive and empty slots, pull and push migration lifecycles, cross-home
signals, message admissions, mailbox target states, and exact copy and detach
operations. Alias staging, receiver revalidation and copying, monitor and alias
lifecycle, receive timers, and selective-receive scans expose the protocol work
that ordinary pid-send counters cannot see. The packet also reports runtime
collection movement and passive socket-list construction. It retains merged
totals and an ordered per-scheduler breakdown.
Supplying `DREAM_BIN` requires an executable already built with that feature.
The distributed daemon is outside this observer slice. Counter recording
perturbs the observed paths, so use this report for attribution and retain a
separate feature-off run for headline throughput.

The collection totals include scheduler-owned slot-boundary, hibernate, and
taskless process passes. Socket-list totals cover the `dreamvm-bif-inet`
builders reached by passive TCP receive and passive binary `{header, N}` only.
They exclude active binary headers built on Tokio reader threads and active TCP
or UDP lists built in `dreamvm-resources`.

For a host-load-tolerant first look at passive list movement, use the existing
`socket_recv_list` and `socket_recv_binary` definitions in
`scripts/perf-subsystems.sh`. Their fixture is
`crates/dreamvm-test-fixtures/sources/subsys_socket.erl`; both run at `+S 1`
with the same framed passive receive workload. Run the observer-enabled DREAM
binary directly in list/binary and binary/list order with a distinct absolute
runtime JSON path for every process. The current subsystem script launches
multiple correctness and hardware-counter processes, so one shared output path
would be overwritten. Internal event counts tolerate unrelated host work;
hardware instructions, cycles, and conclusions still require the quiet-host
procedure above.

At the retained size of 50 frames with 1,200,000 payload bytes each, list minus
binary should report 50 additional charlist invocations, 60,000,000 input
bytes, 60,000,000 list cells, and no binary-header list branch. Compare the
collection movement delta as `(minor_promoted_words +
major_evacuated_words) / (2 * list_cells_constructed)`: a byte charlist uses
two BEAM words per cons cell, so a ratio above one means the spine moved more
than once on average. Retain the raw request, escalation, pass, root-slot, kept,
and dropped counters beside that derived diagnostic.
The provenance-adoption follow-up and remaining 0.58-spine movement are
recorded in
[passive socket list trap adoption](runs/socket-list-trap-adoption-2026-08-02.md).

The focused bit-match walk uses a same-process-shape zero-work control and
requires internal evidence that each subject ran in the requested tier. Its
instruction count is useful preliminary evidence under light concurrency, but
timing, cycles, branch misses, and final conclusions still require a quiet
host.
The cold-start rig likewise alternates each explicitly image-enabled and
production image-detached wall pair AB/BA and retains the ordered observations,
medians, robust spread, and Criterion intervals. Its optional perf/resource
aggregates corroborate attribution; they are not a substitute for the retained
wall-clock noise evidence. The current quiet-host archive and image decision is
[OTP boot archive and BootImage closeout](runs/boot-image-cold-start-2026-07-22.md).
The subsequent
[production-default spot](runs/production-default-cold-start-spot-2026-07-22.md)
confirms the ordinary selector-free Stored archive and detached-image
configuration without repeating the completed A/B.
The [generated AOT measurement](aot-generated-measurement.md) runbook records
the private generated-executable build, size, startup, resource, and counter
boundary. The initial
[generated AOT baseline](runs/aot-generated-2026-07-30.md) and
[matched control](runs/aot-generated-fallback-2026-07-30.md) preserve the
pre-resume regression evidence. The current
[quiet-host workload matrix](runs/aot-generated-matrix-2026-07-31.md) records
the resume-fixed retained workload at `0.927594` times fallback instructions,
a neutral typed-bytecode control, the exact 40,160-byte executable delta, and
the complete build, readiness, fault, and RSS inventory. It finds no meaningful
readiness or RSS advantage and keeps the product boundary internal. The
[AOT/JIT code-generation comparison](experiments/aot-jit-codegen-comparison.md)
defines the matched static and live inspection method. The first
[profile-attributed binary-parse experiment](runs/aot-jit-binparse-attribution-2026-08-01.md)
uses it to reject a local compiler specialization and route the remaining cost
to match-context and term ownership. AOT remains internal and unavailable as a
supported user workflow.
The [generated AOT multi-VM measurement](aot-multivm-measurement.md) separates
an exact minimal-runtime tier ladder from observational OTP startup counters.
It compares cloned and freshly constructed runtime bundles while each VM owns
one real scheduler thread and JIT hook.
The
[Rustler performance-isolation audit](experiments/rustler-performance-isolation.md)
maps compatibility-only work to its normal, dirty, resource, load, and ETF
paths and names the existing component measurements without claiming a
universal Rustler/native speed ratio.
The [CLI nextest concurrency check](runs/nextest-cli-concurrency-2026-07-31.md)
records why process-heavy CLI integration tests retain an eight-binary cap
while nextest slow reports remain distinct from termination.

## Record an experiment

Use [experiments/TEMPLATE.md](experiments/TEMPLATE.md) to record:

- the hypothesis and workload;
- the baseline and candidate revisions;
- the exact command and relevant environment;
- correctness checks;
- counter and wall-clock results; and
- the decision to keep, reject, or revisit the change.

A performance change must preserve the result on both DREAM and the reference
VM. Unsafe implementations also need the feature gate and benchmark evidence
required by ADR 0009.

Keep a `perf/<name>` branch only when its unmerged code remains useful for a
later comparison. List retained branches in [branches.md](branches.md), and
remove the entry when the branch merges or no longer warrants retention.

## Keep the evidence useful

- Update `status.md` in place when the current baseline changes.
- Keep an experiment note when it explains a decision or prevents a likely
  dead end from being repeated.
- Keep a dated file in `runs/` only when a current status, experiment, ADR, or
  design document points to its detailed evidence.
- Let git history own superseded snapshots and unreferenced raw output.

The durable implementation queue belongs in
[the project backlog](../process/backlog.md), not in run notes.

## Directory map

- [status.md](status.md): current measurements against OTP.
- [experiments/](experiments/): hypotheses, results, and decisions by lever.
- [ideal/](ideal/): actual-versus-ideal code generation and reduction models.
- [runs/](runs/): selected dated evidence referenced by a maintained document.
- [subsystem-measurements.md](subsystem-measurements.md): current subsystem
  rows, method, and coverage gaps.
- [investigate-later.md](investigate-later.md): a short list of current
  implementation leads that still need measurement.
- [branches.md](branches.md): useful unmerged experiment branches.
- [quiet-host-measurement.md](quiet-host-measurement.md): reproducible host and
  counter setup.
- [native-cost-calibration.md](native-cost-calibration.md): checked advisory
  instruction evidence for eligible linked native functions.
- [aot-generated-measurement.md](aot-generated-measurement.md): private
  generated-executable AOT build, size, startup, resource, and counter method.
- [experiments/aot-jit-codegen-comparison.md](experiments/aot-jit-codegen-comparison.md):
  provenance, workflow, first result, and stop conditions for matched offline
  AOT and live-JIT code generation.
- [experiments/rustler-performance-isolation.md](experiments/rustler-performance-isolation.md):
  source-locked cost and scheduler-ownership audit for the Rustler adapter.
