# Subsystem performance measurements

For affinity examples, set and export `WORK_CPU` to one allowed logical CPU
and `WORK_CPUS` to the required set of distinct cores, chosen from verified
local CPU topology. Keep work and orchestration cores separate.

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

The opt-in ETF phase rows use the same nested term as `etf_roundtrip`. First
run the strict round-trip oracle with one iteration, then time the phase rows:

```console
SUBSYSTEM_ROWS=etf_roundtrip ETF_ITERS=1 REPEAT=1 scripts/perf-subsystems.sh
SUBSYSTEM_ROWS=etf_encode,etf_decode ETF_ITERS=500 REPEAT=3 \
  scripts/perf-subsystems.sh
```

`etf_encode` repeats `term_to_binary/1` and checks the output size and ETF
version prefix. `etf_decode` prepares one encoded binary, then repeats
`binary_to_term/1` and checks the decoded top-level shape. Both report the
iteration count. These checks are phase controls, not full-fidelity oracles;
the preceding `etf_roundtrip` run checks the strict CRC and equality result
`{85316,2588744882,true}` on the same fixture. The decoder phase includes one
setup encode before its repeated decodes. With `ETF_ITERS=500`, each phase
row should print `{85316,500,true}` on pinned OTP. Phase rows reject zero or
non-positive `ETF_ITERS` values before running a measurement. They are
excluded from the default sweep; `SUBSYSTEM_ROWS=all` includes them.

By default, generated fixtures, certificates, and perf counter files live in
a temporary directory that is removed at exit. Set `SUBSYSTEM_RAW_DIR` to an
external directory to retain them. The script creates a unique `run.*`
subdirectory there and leaves existing contents untouched:

```console
SUBSYSTEM_RAW_DIR=/path/outside/the/repository SUBSYSTEM_ROWS=etf_roundtrip \
  ETF_ITERS=1 REPEAT=1 scripts/perf-subsystems.sh
```

Pin both the correctness and counter processes when collecting a focused
host-local comparison. Each scheduler count has an independent CPU set so the
four-scheduler control can use distinct physical cores:

```console
CPU_SET_S1="$WORK_CPU" CPU_SET_S4="$WORK_CPUS" SUBSYSTEM_ROWS=counters_add \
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
| `etf_encode` | Repeated `term_to_binary/1` over the ETF fixture term | `+S 1` |
| `etf_decode` | Repeated `binary_to_term/1` over its encoded fixture term | `+S 1` |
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
The former interpreter and live-JIT field-walk probe was retired with the
owning-term generated execution entry. Its method, counter checks, and results
remain in the [ownership repair run](runs/bitmatch-ownership-repair-2026-08-02.md)
and [shared-command rejection run](runs/bitmatch-shared-command-rejection-2026-08-02.md).
Any new focused measurement needs a probe on the selected resident runtime.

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
