# Stress / soak test harness plan (v0.6 readiness gate)

## Context

The v0.6 perf bar (per `docs/stewardship/performance-bar.md`) requires
"comparable-or-better vs C BEAM on the named workloads." The criterion
suite (`dreamvm-interp`, `-bif-erlang`, `-mailbox`, `-gc`) and
`scripts/perf-throughput.sh` cover point-in-time throughput. Neither
covers *sustained operation*: leak patterns, table growth, FD
accumulation, process table churn, and signal queue saturation only
surface after minutes to hours under realistic mixed load.

The soak harness fills that gap. It is a production-readiness gate, not
a regression guard -- it runs once per readiness walk, not on every
push.

## Target workload

Phoenix LiveView under sustained mixed load:

- HTTP GET + WebSocket upgrade loop (LV mount + disconnect + reconnect).
- Cross-node Presence churn (joins / leaves / heartbeats at fixed rate
  via the PG layer).
- Cross-node PubSub broadcast (periodic flood from n1 to n2/n3
  subscribers).
- Rolling hot-reload mid-traffic (every N minutes, trigger a code swap
  on the live cluster; assert no dropped sessions).

The cluster is the same 3-node TLS mesh the G1b acceptance suite uses
(`start_cluster_with_acceptance_app`). The soak driver is external:
an HTTP + WebSocket load generator pointed at the cluster's HTTPS
endpoints.

## Gate durations

Three durations; each shorter gate is a prerequisite for the longer:

| Gate | Duration | Trigger |
|------|----------|---------|
| S1   | 1h       | Before every v0.6 readiness-walk milestone |
| S2   | 4h       | Before v0.6 declares production-grade |
| S3   | 24h      | Final pre-tag gate; gating the v0.6 tag itself |

The 1h gate runs manually by the release-readiness engineer. 4h and 24h
run as nightly GitHub Actions jobs on a dedicated headless runner (see
CI integration below).

## Metrics to capture

The soak collector samples on a fixed interval (default: 10s). All
samples are written to a NDJSON log (`soak-<timestamp>.ndjson`) in the
run output directory for post-analysis and comparison across runs.

### Memory (RSS)

Collected from `/proc/<pid>/status` (`VmRSS`) for each daemon child.
Failure mode: linear RSS growth over the run (slope test: RSS at t=T
more than 2x RSS at t=T/2, after a 5-minute warm-up window).

### GC behaviour

Polled via DREAM's telemetry endpoint (`/metrics` or equivalent) if it
exists; otherwise inferred from RSS delta between samples (a stable RSS
with zero external allocation = GC is reclaiming correctly). When the
multi-scheduler substrate lands (Chain S), minor-GC and major-GC counts
per scheduler are the target metrics.

### File descriptor count

Collected from `ls /proc/<pid>/fd | wc -l` for each daemon pid.
Failure mode: FD count that grows without bound (more than `baseline *
2` after warm-up, or any absolute count exceeding the soft cap of 1024
FDs per node for the test workload).

### Process table size + churn

Polled via `erlang:system_info(process_count)` if the daemon exposes a
control-plane endpoint (not yet); alternatively, counted from the DREAM
telemetry tick if that surface ships. Failure mode: process count that
grows without plateauing (zombie processes that are never reaped).

### Atom table growth

Polled via `erlang:system_info(atom_count)`. Failure mode: atom count
that grows at a rate exceeding 1 atom/second averaged over a 10-minute
sliding window after warm-up (baseline OTP atom count is ~20k; dynamic
atom creation from user data is an explicit DoS vector even on
single-tenant nodes). The lock-free atom-table read path (a CONTINGENT
v0.6 item per the performance-bar doc) is worth landing if atom-intern
throughput appears in profiles at scale.

### Signal queue depth distribution

Polled per-process via `process_info(Pid, message_queue_len)` on a
sample of long-lived processes (the PG workers, the endpoint supervisor,
the pubsub dispatcher). Failure mode: a queue that grows without draining
(consumer is stuck / blocked; process is not getting scheduled).

## Failure modes and thresholds

| Metric | Pass | Warn | Fail |
|--------|------|------|------|
| RSS per node at end | <= 1.5x RSS at warm-up | 1.5-2x | > 2x |
| RSS slope (t=T vs t=T/2) | < 1.2x | 1.2-1.5x | >= 1.5x |
| FD count at end | <= baseline + 10 | baseline + 10 - 50 | > baseline + 50 |
| Process count plateau | plateaus within 2min of warm-up | grows slowly | never plateaus |
| Atom count growth rate (post warm-up) | < 0.1 atom/s | 0.1-1 atom/s | >= 1 atom/s |
| Signal queue depth (p99) | < 100 | 100-1000 | >= 1000 |
| HTTP p99 latency vs C BEAM | <= 1.5x | 1.5-2x | > 2x |
| WS broadcast p99 latency vs C BEAM | <= 1.5x | 1.5-2x | > 2x |
| Dropped sessions during rolling reload | 0 | -- | any |

Thresholds are matched to the v0.6 performance-bar policy (1.5x worst
case vs C BEAM). The warm-up window is 5 minutes for S1 and S2; 15
minutes for S3.

## Harness architecture

### Which crates

The soak harness lives in `scripts/` (like the existing `perf-
throughput.sh` and `perf-cold-start.sh`). No new Rust crates. Rationale:
the harness drives external processes and interprets their output; it
does not need Cargo. A shell + Python combination is the right shape.

Three scripts:

```
scripts/soak-run.sh          # top-level orchestrator: start cluster,
                             # start load driver, start collector,
                             # wait for duration, stop all, emit report.
scripts/soak-collect.py      # metric sampler: polls /proc/<pid>/... and
                             # any available telemetry endpoint; writes
                             # NDJSON samples.
scripts/soak-report.py       # post-run analysis: reads the NDJSON log,
                             # applies thresholds, emits pass/warn/fail
                             # per metric, prints a summary table.
```

The load driver is an external tool (`wrk2` or `k6`) rather than a
custom Rust binary. Rationale: the v0.5 throughput harness already plans
for `wrk`/`hey`/a custom WS client; the soak driver is the same
external tool running for a longer window with a lower RPS to produce
steady-state load rather than saturation.

### Where to hook metric collection

| Metric | Hook point |
|--------|------------|
| RSS | `/proc/<pid>/status` VmRSS (Linux only; CI runners are Linux) |
| FD count | `/proc/<pid>/fd/` entry count |
| Process count | `dreamvm-cli` control-plane endpoint if available; else DREAM telemetry tick log |
| Atom count | Same control-plane endpoint (maps to `erlang:system_info(atom_count)`) |
| Signal queue | Same endpoint, sampling the well-known long-lived pids |
| GC counters | DREAM telemetry tick (when multi-scheduler ships) |

The control-plane RPC surface is noted as absent in the acceptance scope
doc. Until it exists, the soak collector falls back to log-line parsing
(DREAM logs scheduler ticks to stderr; the collector captures stderr and
extracts counts from structured log lines if they are available). This
is explicitly a fallback -- the right fix is the control-plane endpoint,
which is a v0.6 backlog item.

### Load driver configuration

Default steady-state parameters for the S1 gate:

- 50 concurrent HTTP clients (LiveView mount loop: GET / + WS upgrade +
  park for 30s + disconnect + reconnect).
- 10 Presence churn goroutines (join/leave/heartbeat at 1Hz each).
- 5 PubSub broadcast goroutines (one broadcast/second per goroutine,
  fan-out to all 50 WS subscribers on all three nodes).
- Rolling hot-reload trigger: every 10 minutes.

Parameters scale to the gate (S2/S3 use a higher client count; the
exact multiplier is determined by the first S1 run against both DREAM
and C BEAM to find the saturation point for each).

## CI integration

### Manual (S1 -- 1h)

`just soak-1h` (to be added to the `justfile`):

```bash
scripts/soak-run.sh --duration 1h --output /tmp/soak-1h-$(date +%s)
```

Runs on the developer machine before the readiness walk. The report is
pasted into the release-readiness checklist.

### Nightly (S2/S3 -- 4h/24h)

A GitHub Actions workflow (`nightly-soak`) on a schedule:

```
on:
  schedule:
    - cron: '0 2 * * *'   # 02:00 UTC nightly (S2)
  workflow_dispatch:
    inputs:
      gate:
        description: 'Gate to run (s1 / s2 / s3)'
        default: s2
```

The nightly job:

1. Checks out `main`.
2. Runs `cargo build --release -p dreamvm-cli`.
3. Runs `just acceptance-fixtures` (provisions OTP/Elixir/Phoenix ebins).
4. Runs `scripts/soak-run.sh --duration 4h --output soak-out/`.
5. Runs `scripts/soak-report.py soak-out/` and posts the summary as a
   job summary (GitHub Actions `$GITHUB_STEP_SUMMARY`).
6. Fails the job if any metric is in the Fail band.

S3 (24h) is manual-dispatch only (`workflow_dispatch` with `gate: s3`),
run as a one-off before the v0.6 tag.

The nightly runner needs the full OTP toolchain (mise + the pinned OTP
28.3). The workflow uses the same `ERLY_OTP_VERSION` env var and `mise
exec` routing the acceptance harness already uses.

## Prerequisites (not yet available)

The following must exist before the soak harness can produce meaningful
results:

1. **G1b fully green.** The harness needs a live Phoenix endpoint
   serving WS sessions. G1b is blocked on the OTP/Elixir substrate
   (file I/O, C-BIF stubs). The soak harness is planned here; it does
   not run as a gate until G1b passes.

2. **Control-plane telemetry endpoint.** The clean path for
   `process_count` / `atom_count` / `message_queue_len` sampling.
   Without it the collector falls back to log-line parsing, which is
   fragile. The endpoint is a v0.6 backlog item.

3. **Multi-scheduler substrate.** Per-scheduler GC counters and
   signal-queue depth metrics are only meaningful under multi-scheduler.
   The soak harness includes them in the schema; they are populated as
   zero/unknown until Chain S lands.

4. **`wrk2` or `k6` on the CI runner.** The nightly workflow installs
   the load driver as a step (not a system dependency).

## Relationship to existing measurement infrastructure

- `scripts/perf-throughput.sh` -- point-in-time throughput (short
  burst, saturation test). Soak is the long-duration complement.
- `scripts/perf-cold-start.sh` -- boot latency. Orthogonal.
- `crates/dreamvm-acceptance/tests/perf.rs` -- the G3a cold-start Rust
  test. Orthogonal; the soak harness is a shell script, not a Rust test.
- Criterion benches -- microbenchmarks, per-crate. Orthogonal.

The soak harness is the fourth leg: the one that proves "no resource
leak under sustained mixed load," which none of the other three measure.

## Open questions

1. **Load driver choice.** `wrk2` provides Poisson-distributed
   arrivals (closer to real traffic than `wrk`'s fixed-concurrency
   shape); `k6` has a native WS client and Presence simulation is
   straightforward to script. First S1 run picks whichever is
   installable on the CI runner without a custom build.

2. **Atom growth threshold.** The 1 atom/s threshold is conservative.
   A real Phoenix app creates atoms from module names, function names,
   and channel topic strings. The baseline (atoms at warm-up end) needs
   to be measured against C BEAM running the same workload to set a
   BEAM-relative threshold rather than an absolute one.

3. **FD cap on CI.** Linux default per-process FD limit is 1024 (soft).
   The CI runner may have a lower limit. The soak script should check
   `ulimit -n` before starting and skip (not fail) if it is below 512.

4. **Log-line parsing fragility.** If the telemetry endpoint is not
   available, the collector falls back to stderr parsing. This is
   explicitly temporary; when the control-plane endpoint ships, remove
   the log-line path. Document the fallback in `soak-collect.py` with a
   `# TODO: remove when control-plane endpoint lands` comment.
