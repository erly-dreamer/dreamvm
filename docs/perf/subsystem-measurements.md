# Subsystem performance measurements

The subsystem rig compares runtime paths that are not represented well by the
main compute and scheduler benchmarks. It runs the same Erlang workload on
DREAM and the pinned OTP release, checks that both produce the same answer,
and reports boot-subtracted instruction and cycle counts.

Use these rows to find a performance problem before choosing an implementation
change. A plausible optimization without a measured row belongs in the
[investigation queue](investigate-later.md), not in this guide.

## Run the current rows

Build the release CLI, then run the rig on a quiet host with `perf` and
OpenSSL installed:

```console
cargo build --release -p dreamvm-cli
scripts/perf-subsystems.sh
```

Increase the sample count when collecting evidence for a decision:

```console
REPEAT=7 scripts/perf-subsystems.sh
```

Select one or more named rows when a focused investigation does not need the
full sweep. A comma or space separates multiple names:

```console
SUBSYSTEM_ROWS=counters_add REPEAT=7 scripts/perf-subsystems.sh
```

Pin both the correctness and counter processes when collecting a focused
host-local comparison. Each scheduler count has an independent CPU set so the
four-scheduler control can use distinct physical cores:

```console
CPU_SET_S1=0 CPU_SET_S4=0-3 SUBSYSTEM_ROWS=counters_add \
  REPEAT=7 scripts/perf-subsystems.sh
```

The script also accepts per-row size variables such as `SOCK_PKTSIZE`,
`ETF_ITERS`, and `TIMER_N`. Keep a workload comfortably above the boot floor;
the report marks rows whose boot share is too large for a useful comparison.

## Covered paths

| Row | Workload | Scheduler settings |
| --- | --- | --- |
| `socket_recv_binary` | Passive framed TCP receive in binary mode | `+S 1` |
| `socket_recv_list` | Passive framed TCP receive in list mode | `+S 1` |
| `tls_record` | TLS send and receive over one connection | `+S 1` |
| `binary_parse` | Bit-syntax field traversal and binary search | `+S 1` |
| `zlib_codec` | One-shot and streaming compression over iodata | `+S 1` |
| `etf_roundtrip` | `term_to_binary` and `binary_to_term` over nested terms | `+S 1` |
| `timer_churn` | Start, cancel, and deliver many short timers | `+S 1` |
| `counters_add` | Contended updates to one shared counter | `+S 1`, `+S 4` |

The fixtures live in
`crates/dreamvm-test-fixtures/sources/subsys_*.erl`. Each row prints one
comparable result before measurement, so a correctness difference fails the
run instead of producing a misleading ratio.

OTP runs with scheduler busy-waiting disabled. DREAM uses its normal parking
policy. Boot instructions and cycles are measured separately for each VM and
scheduler count, then subtracted from the row. Read instruction and cycle
ratios together: instructions are the more stable measure under incidental
host load, while a larger cycle gap can reveal allocation or cache stalls.

The first retained baseline is
[subsystem-baselines-2026-07-10.md](runs/subsystem-baselines-2026-07-10.md).
Re-run the rig before acting on those numbers; they are evidence for that
revision, not current status.

## Isolate the bit-match walk

The broad `binary_parse` row remains the acceptance-level comparison with OTP.
When attribution points specifically at the full 32-bit field walk, use the
focused interpreter and live-JIT probe:

```console
cargo build --release -p dreamvm-jit-cranelift \
  --example bitmatch_walk_probe \
  --features unsafe-jit,test-observability
REPEAT=3 scripts/perf_bitmatch_walk.py
```

Both modes load the committed `jit_bitmatch.beam` fixture, use the same module
generation and BIF table, and run the same short warmup. Each measured process
has a matching zero-iteration control, so subtraction removes loading,
lowering, compilation, and warmup work before the script reports counters per
32-bit field. The result must remain identical, interpreter native counters
must stay at zero, and every JIT process must prove both a cache insertion and
native completion. These checks prevent interpreter fallback from being
reported as JIT work. The opt-in dispatch counters also require every complete
field to have one match attempt, helper entry, unique-context projection, and
cursor commit. Each full walk adds one terminal attempt and rollback, while a
shared-context fallback fails the measurement. Allocation and re-box evidence
remains in the focused `stats_alloc` meter rather than these event counters.

Instructions can guide preliminary work while the host has light concurrent
activity. Treat cycles, branch misses, task clock, and any final conclusion as
quiet-host evidence. A retained performance decision still needs repeated
quiet samples, the broad `binary_parse` comparison, and any allocation or
helper-event counters relevant to the proposed change.

## Rows still to add

The following gaps have useful OTP oracles but no maintained measurement row:

- distribution small-message round trips and RPC across two nodes;
- process-exit fanout with many links, monitors, aliases, ports, timers, and
  ETS tables;
- active tracing overhead for call counts, time, and memory;
- cold file, archive, and module-loading paths; and
- a QLC workload that covers list, ETS, DETS, Mnesia, match-spec, and temporary
  file paths.

Add a row when its result can be compared directly across both VMs and its
workload clears the boot floor. Prefer a small fixture with one purpose over a
large application whose attribution is ambiguous. Record a dated run only
when a maintained status, experiment, ADR, or backlog entry needs the detailed
evidence.
