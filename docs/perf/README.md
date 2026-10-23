# DREAM performance

This directory contains the measurements, benchmark rigs, and experiment notes
used to improve DREAM without weakening BEAM compatibility or scheduler
fairness.

Start with [status.md](status.md) for current standing and evidence limits.
Historical DREAM recovery and pinned-OTP comparison remain separate obligations.
The performance target and unsafe-code rules live in the
[performance stewardship guide](../stewardship/performance.md), ADR 0023,
ADR 0009, and ADR 0021.

The [C1/C3 recovery lessons](c1-c3-recovery-lessons.md) preserve the concrete
runtime findings. The [joint delivery plan](../plans/runtime-architecture-ceiling-removal.md)
uses them alongside same-pid Rust interop. The older
[structural review](c1-c3-structural-review.md) retains its dated source context;
it is not a current-tip baseline.

## Run the main measurements

Build a release executable before running performance scripts:

```console
cargo build --release -p dreamvm-cli
```

The maintained entry points are:

- `scripts/perf-throughput.sh` for compute and process microbenchmarks;
- `scripts/perf-counters.sh` for instruction and hardware-counter comparisons;
- `scripts/perf-subsystems.sh` for networking, codecs, timers, and counters;
- `scripts/perf-daemon.sh` for scheduler-count comparisons through the daemon
  path;
- `scripts/perf-app-latency.sh` and
  `scripts/perf-phoenix-liveview-load.sh` for application workloads;
- `scripts/perf-process-density.py` for paired idle-process memory density;
- `scripts/perf-cold-start.sh` for startup;
- `scripts/perf-aot-generated.py` for the private generated-executable AOT
  boundary;
- `scripts/perf-aot-multivm.py` for generated AOT loading and JIT ownership
  across several embedded VMs in one process; and
- `scripts/perf-dist-throughput.sh` for distribution round trips.

`just native-boundary-bench` measures codec and resident native-service calls
through the public Rust facade. The boundary and interpretation are described
in [the Rust interop performance guide](../reference/rust-sdk/performance.md).
Maintainers investigating default native-function costs can collect physical-
work evidence with the fail-closed
[advisory native-cost measurement](native-cost-calibration.md) runbook. That
evidence does not derive reductions or change runtime costs. The
[BIF authoring design](../design/native/bif-authoring-ergonomics.md) records the
current pause boundary and the need for a real process measurement context.
[Boot archives and startup](../design/boot-startup.md) preserves the measured
archive choice; unfinished cleanup lives in the backlog.

This directory is organised as method, standing, levers, and evidence:
[`status.md`](status.md) is where things stand now,
[`rejected/`](rejected/README.md) holds one file per crate listing the changes
tried and not adopted, with verdicts, [`experiments/`](experiments/README.md)
holds explanations of multi-step investigations, [`runs/`](runs/README.md) holds
selected dated Markdown summaries, and [`ideal/`](ideal/README.md) is a bounded
study. The rigs those runs execute are executables and live in
`scripts/perf-rigs/`.

Use a quiet host and interleave comparator/candidate samples for timing
decisions. Match scheduler settings. Report whole-command work, including boot,
when that is the original metric. A subsystem probe may also subtract its own
matched zero-work control; never borrow startup cost from a different command
or use subtraction to hide the original regression.
[Quiet-host measurement](quiet-host-measurement.md)
and [the ideal-code study](ideal/README.md) describe the exact procedure.
The fixed-work `pingpong.escript` message rig emits one stable record in this
form:

```text
schema=dreamvm-perf-v1 workload=pingpong requested=N completed=N elapsed_ms=T
```

The `gs_pingpong.escript` rig is an exact client-protocol ladder over one
unchanged `gen_server` callback and timed loop:

```console
scripts/perf-rigs/gs_pingpong.escript call_infinity N
scripts/perf-rigs/gs_pingpong.escript send_request N
scripts/perf-rigs/gs_pingpong.escript call_default N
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
The safe, feature-gated
[term heap word proof](experiments/term-heap-word-proof.md) fixes the exact
selected 64-bit tag, direct-address, external-owner, header, forwarding, and
legacy-descriptor contract. Its safe backend proves owner-minted direct and
external projection, strict provenance, complete quiescence before reuse, and
zero external probes on the direct path without changing production `Term` or
runtime paths.
The follow-on
[external manifest lease authority packet](experiments/external-manifest-lease-authority.md)
provides the safe consuming term-layer lifetime nucleus and exact attachment
epoch behavior while leaving fragment storage, root policy, and production
`Term` integration to their owning higher layers.
The temporary
[term-heap kernel build authority](experiments/term-heap-kernel-build-authority.md)
makes the safe migration heap mutually exclusive with the old arena and every
generated native entry while preserving safe lowering and AOT object
inspection.

The maintainer-only process-density packet runs the same committed
`spawn_idle.beam` on DREAM and the mise-pinned OTP runtime. The `dreamvm run`
path drives one persistent `Scheduler` synchronously through
`Vm::run_scheduled`, while OTP is explicitly pinned with `+S 1:1`; runtime
order alternates for each repetition and population. One child provides both
its stabilized zero-worker baseline and its target-population snapshot. This
same-PID subtraction avoids treating unrelated VM startup and allocator floors
as worker memory. One adjacent DREAM/OTP block at a population is the matched
sampling unit.

The fixture starts workers sequentially. Each worker sends an immediate atom
before tail-calling its indefinite receive, and the coordinator checks
`process_info(Pid, status)` until that exact worker is waiting. The coordinator
retains no population-sized PID or acknowledgement collection.

Worker creation is interruptible and FIFO-gated. The fixture emits a setup
marker, opens the control FIFO, and emits the stable zero-worker baseline
marker. It then blocks before every bounded increment until the harness writes
an exact authorization count and emits a progress marker after each completed
increment:

```text
{dreamvm_process_density_ready,Target,Spawned,ProcessCount,Schedulers,
 SchedulersOnline}
```

Every marker must report an actual scheduler topology of one total and one
online scheduler. The first marker establishes the runtime's control-process
floor. Every later marker must satisfy
`ProcessCount - InitialProcessCount = Spawned`, so missing workers and hidden
fixture processes fail the run. The harness then reads `/proc/<pid>/stat`,
`status`, and `smaps_rollup` from that same child.

The `dreamvm-process-density-v3` packet retains raw fault, virtual, resident,
file, shared, private, anonymous, huge-page, swap, page-table, and thread
fields. Missing kernel-optional fields are named in each snapshot and core
fields fail loudly. Signed baseline marginals are retained for PSS, RSS,
private, anonymous, and high-water RSS even when allocator noise makes a
marginal nonpositive. Ratios are descriptive and exist only when both matched
marginals are positive. Median, median absolute deviation, interquartile range,
range, and DREAM-minus-OTP contrasts are descriptive summaries. The packet
makes no noninferiority claim. PSS is the preferred shared-artifact view;
private and anonymous memory are the process-owned views, while RSS and HWM are
diagnostics for residency and earlier peaks.

The sampled endpoint is immediate post-spawn parked residency. `--hold-ms`
keeps the subject alive after its final marker for harness safety; it is not a
pre-snapshot aging interval. Post-purge or aged-idle shrink is a separate
future endpoint. PSS can also move when unrelated processes map or unmap a
shared artifact without changing pressure counters. Private and anonymous
marginals tolerate unrelated compute better, while a retained PSS comparison
still needs a stable shared-mapping population, normally a quiet host.

Run the maintained 10K and 100K ladder with:

```console
just perf-process-density
```

Use explicit counts to extend the ladder toward a host's safe capacity or to
run a smoke:

```console
python3 scripts/perf-process-density.py --counts 0,10 --repetitions 1
python3 scripts/perf-process-density.py \
  --counts 10000,100000,200000 --memory-cap-mib 8192 \
  --output /var/tmp/dreamvm-process-density.json
```

Before and after every increment, the harness re-reads host memory and the
subject's cgroup. It resolves cgroup v1 or v2 through `/proc/self/mountinfo`,
then walks from the membership leaf through every visible ancestor. Admission
uses the smallest remaining bound, calculated from each ancestor's own current
usage and hard or `memory.high` limit. The packet records that a cgroup
namespace can hide authorities above its visible mount root.

The run fails on cgroup event or fail-count increases, `under_oom`, subject or
cgroup swap growth, excessive host swap activity, changing membership, or
memory PSI totals beyond the declared fractions. Monotonic counter decreases
also fail as invalid evidence. These counters make the packet tolerant of
unrelated compute activity while rejecting memory pressure that can distort
resident measurements. Each subject window and an outer window spanning the
complete adjacent DREAM/OTP block are checked, so cleanup and startup gaps do
not escape validation. Thresholds and every before/after delta remain in the
packet.

Increments are bounded by both process count and a conservative memory slope.
After the same child exposes its zero-worker `VmSize`, the parent applies an
`RLIMIT_AS` ceiling to that child before authorizing workers. Linux has no
portable per-child RSS ceiling at this boundary, so the packet records that
limitation instead of claiming a hard RSS sandbox. The harness also enforces
`--max-processes`, a resident cap, a share of current headroom, and a minimum
availability floor.

One global monotonic deadline covers tool resolution, startup, FIFO setup,
worker creation, and sampling. Release compilation stays outside the harness;
the `just` recipe builds first. Every measured subject starts in its own process
group. Subject cleanup waits for the whole
group to disappear and escalates from TERM to KILL when necessary; the registry
entry is removed only after that proof. Measured subjects run from the
per-observation temporary
directory, with Erlang crash dumps directed there, so an expected bounded
failure cannot dirty the checkout. Signals defer cleanup to the ordinary outer
`finally` path. When `--output` is supplied, a failed campaign retains
completed blocks, complete invalid blocks with their health windows, unpaired
completed observations, attempts, and the failure reason in a partial packet.

The default Erlang executable comes from the repository's mise pin. The
harness verifies the exact full OTP version and records hashes for the wrapper
and resolved emulator. `--erl` is an explicit unpinned override and is labeled
as such. `ERL_AFLAGS`, `ERL_FLAGS`, `ERL_ZFLAGS`, and other ambient Erlang
runtime overrides are removed for both subjects; their names, but not values,
are recorded. The packet also records kernel, CPU, affinity, host and cgroup
memory, resource-limit, libc, and allocator-environment provenance.

The pure harness suite is mandatory in `just gate` and full preflight:

```console
just test-perf-process-density
```

The release-binary smoke remains explicit because it starts both runtimes:

```console
just test-perf-process-density-integration
```

This is an idle aggregate host-process foundation. It does not complete the
RA-0 process-density work package, expose VM-internal accounting, distinguish
every process-memory component listed in the runtime architecture plan, select
a representation, supply retained statistical inference, or claim a portable
maximum capacity. A safe-capacity ladder reports only the largest exactly
completed population as a lower bound. Retained comparisons still need a
predeclared count ladder and sampling design appropriate for that machine.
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
every scheduler. The deterministic packet joins useful and normal process
slots, park attempts, cross-home process signals, message admissions, mailbox
target states, and exact copy and detach operations. Alias staging, receiver
revalidation and copying, monitor and alias lifecycle, receive timers, and
selective-receive scans expose the protocol work that ordinary pid-send
counters cannot see. The packet also reports runtime collection movement,
every exact map-update backend, operation,
source, outcome, and size bucket, plus every code-service operation, fallback,
and terminal. A saturated or nonconserving code-service snapshot is invalid.
The report retains merged totals and an ordered per-scheduler breakdown.
Inline continuation is conservatively disabled, so the packet has no
fast-resume decision section.
Supplying `DREAM_BIN` requires an executable already built with that feature.
The distributed daemon is outside this observer slice. Counter recording
perturbs the observed paths, so use this report for attribution and retain a
separate feature-off run for headline throughput.

The term observer's
[detached graph evidence](experiments/detached-graph-observation.md) separates
current physical off-heap copy and refcounted-binary retention from the
fragment lifecycle that RA-2 has not implemented yet. It intentionally omits
attach, integrate, retire, and manifest-release values until those transitions
have explicit owners.

The completed
[owner-granted balancing tournament](experiments/owner-granted-balancing-tournament.md)
selected a reservation handshake for its bounded ownership proof. Production
now uses the fixed-home `ResidentStore` and its exact `RunLease` without
resident movement, and no compiled balancing candidate remains. The experiment
document retains the historical counter and payload measurements.

The completed
[PID-directory and resident-layout tournament](experiments/pid-directory-resident-layout-tournament.md)
selected stable ingress plus the scheduler-local boxed `ResidentStore` now
used in production. The candidate feature and example were deleted after
selection. The experiment document retains the historical measurements and
its one-GiB known-layout byte-budget calculation, which is not a safe capacity.

The completed
[owner/run-transfer lease tournament](experiments/run-transfer-lease-tournament.md)
selected the borrowing scheduler-local `RunLease` now used by production
`ResidentStore`. Production rejected resident transfer and remains fixed-home.
The candidate feature and example were deleted after selection; historical
movement measurements remain only in the experiment document.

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
than once on average. Include the relevant request, escalation, pass, root-slot, kept, and dropped
counter totals in the small summary table beside that derived diagnostic.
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
The
[current-native statepoint observation](experiments/current-native-statepoint-observation.md)
joins VM-neutral semantic statepoints to exact current-emitter work while
keeping static CLIF callsites, dynamic native entries, and code-lifetime
ownership in separate denominators. It is the retained current control for the
RA-6 execution tournaments, not a target frame or statepoint design.
The
[running-register storage tournament](experiments/register-storage-tournament.md)
replays that control and exact execution facts through the three RA-6 storage
candidates. It retains A as a provisional capability leader, with pool
concurrency and dynamic boundary frequency still required before production
selection.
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
- Keep useful raw outputs in a working directory outside the repository. Do
  not commit session JSON/JSONL, compressed dumps, logs, profiles, host
  inventories, or environment captures.
- Review Markdown findings, commands, settings, and small tables for host paths,
  identifiers, and incidental environment details before committing.
- Remove superseded or redundant notes; git history retains prior prose. A
  decision does not need permanent raw receipts.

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
- [experiments/current-native-statepoint-observation.md](experiments/current-native-statepoint-observation.md):
  semantic statepoints, current emitted work, register publication, dynamic
  boundary separation, and explicit backend gaps.
- [experiments/register-storage-tournament.md](experiments/register-storage-tournament.md):
  source-ordered RA-6 register storage, rewrite coherence, static work, density,
  adjudication, and production prerequisites.
- [experiments/rustler-performance-isolation.md](experiments/rustler-performance-isolation.md):
  source-locked cost and scheduler-ownership audit for the Rustler adapter.
- [experiments/owner-granted-balancing-tournament.md](experiments/owner-granted-balancing-tournament.md):
  counter-first RA-3 balancing selection and bounded-proof boundary.
- [experiments/pid-directory-resident-layout-tournament.md](experiments/pid-directory-resident-layout-tournament.md):
  counter-first RA-4 PID-directory and resident-layout selection, memory
  arithmetic, and bounded lifetime proof.
- [experiments/run-transfer-lease-tournament.md](experiments/run-transfer-lease-tournament.md):
  bounded RA-3/RA-4 owner, run-lease, move-only resident, recovery, and endpoint
  lifecycle proof with exact work and layout comparison.
- [gc-cadence-baseline.md](gc-cadence-baseline.md):
  GC cadence baseline across 19 BIF families against OTP.
