# Performance status

This page records the latest maintained performance baseline. Ratios are DREAM
divided by OTP, so lower is better. Measurements compare the default release
build with OTP 29.0.1 at matched scheduler settings.

The complete v0.7 cut record is
[v0.7-cut-2026-07-11.md](runs/v0.7-cut-2026-07-11.md). That remains the latest
full-system baseline. v0.8 has added Rust interop and assembly work since that
measurement; do not present the v0.7 figures as a current release claim until
the full meter is rerun.

## CPU instruction baseline

The v0.7 cut used the default jemalloc and JIT configuration. These rows come
from `scripts/perf-counters.sh` with boot cost removed.

| Workload | DREAM instructions | OTP instructions | Ratio |
| --- | ---: | ---: | ---: |
| fib | 2.811 B | 2.840 B | 0.99 |
| mutual recursion | 12.329 B | 12.012 B | 1.03 |
| tail-call chain | 1.776 B | 2.942 B | 0.60 |
| ring | 7.031 B | 2.111 B | 3.33 |
| gen_server | 28.312 B | 3.251 B | 8.71 |

The compute-specialized JIT rows are at or faster than the reference VM. Ring
and gen-server workloads remain dominated by process and term machinery rather
than arithmetic code generation.

### v0.8 stack-accounting check

The combined heap/stack accounting work changed the native recursion hot path,
so the three compute rows were rerun on 2026-07-16 with `REPEAT=5`. This is a
focused regression check, not the full v0.8 release baseline.

The first implementation called the general heap-capacity shim at every plain
`Allocate`, which nearly doubled non-tail recursion work. Consolidating the
allocation counters and giving the statically non-allocating typed path a
cached stack limit recovered most of that increase:

| State | fib instructions | mutual-recursion instructions | tail-call-chain instructions |
| --- | ---: | ---: | ---: |
| Before combined stack accounting | 2.820 B | 12.376 B | 1.888 B |
| General capacity shim on every `Allocate` | 5.011 B | 21.987 B | 1.892 B |
| Cached typed stack limit | 3.529 B | 15.772 B | 1.887 B |

| Workload | DREAM instructions | OTP instructions | Instruction ratio | DREAM cycles | OTP cycles | Cycle ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| fib | 3.529 B | 2.842 B | 1.24 | 0.642 B | 0.659 B | 0.98 |
| mutual recursion | 15.772 B | 12.015 B | 1.31 | 2.681 B | 2.638 B | 1.02 |
| tail-call chain | 1.887 B | 2.944 B | 0.64 | 0.468 B | 0.527 B | 0.89 |

Exact stack accounting adds simple generated instructions to non-tail
recursion, but the cycle rows remain at parity with OTP. Typed fused recursion
caches the entry capacity only because its admission rules exclude heap
allocation; other native regions continue through the live capacity check.

## Subsystem instruction baseline

These rows come from `scripts/perf-subsystems.sh` on the same cut build.

| Workload | DREAM instructions | OTP instructions | Ratio | Note |
| --- | ---: | ---: | ---: | --- |
| socket receive, binary | 2.132 B | 3.813 B | 0.56 | DREAM faster in this run |
| TLS record | 1.475 B | 3.052 B | 0.48 | Short, handshake-heavy row |
| zlib codec | 2.284 B | 2.548 B | 0.90 | DREAM faster in this run |
| ETF round trip | 8.892 B | 2.724 B | 3.26 | Term construction and copying |
| timer churn | 3.771 B | 1.379 B | 2.73 | Boot share remains material |
| socket receive, list | 21.128 B | 7.516 B | 2.81 | List construction |
| binary parse | 48.494 B | 2.736 B | 17.73 | Interpreter/JIT coverage gap |
| counters add | 46.279 B | 2.956 B | 15.66 | Term representation and updates |

The TLS row is not a bulk-throughput claim: one short connection gives the
handshake a large share of the sample. Use a sustained transfer workload before
making a TLS throughput decision.

A 2026-07-17 rebaseline on a different host (instruction ratios only; see
[subsystem-rebaseline-2026-07-17.md](runs/subsystem-rebaseline-2026-07-17.md))
surfaced two v0.8 regressions on rows that were never re-measured after the
stack-accounting change. `timer_churn` had regressed to a 57x ratio from an
O(n^2) per-receive signal-queue scan and is **fixed** (back to a 3.29 ratio).
`socket_recv_list` regressed ~15.8x (now a 44x ratio) from repeated GC
evacuation of the growing charlist and is **open** -- a distinct cause tracked
in the backlog. ring and gen_server instruction ratios also rose from the v0.7
figures above and are pending root-cause.

## Memory and startup

- `scripts/perf-spawn-rss.sh` measured about 4.0 KiB of resident memory per
  process, compared with about 2.4 KiB on OTP.
- The current quiet-host
  [OTP boot archive and BootImage closeout](runs/boot-image-cold-start-2026-07-22.md)
  measured the historical synthetic kernel row at 105.69-106.04 ms, still above
  its `<100 ms` bar. The public integrated boundary is separate.
- The follow-up
  [selector-free production-default spot](runs/production-default-cold-start-spot-2026-07-22.md)
  measured 113.49 ms at the integrated image-detached boundary and a 415.434 ms
  production-process median. It confirmed 202 Stored / 1,326 Deflated entries,
  no archive selector, and zero accepted, zero raw-fallback, and 74
  not-considered image admissions. This spot did not run the historical row,
  so that bar remains open.
- Storing the exact 202 BEAM entries selected by OTP's no-dot boot script
  improved the primary embedded CLI median by 3.25% and integrated boot by
  8.00%, for a 2,028,592-byte larger archive. This bounded policy is now the
  production default; an explicit `deflated` selector retains the compact
  all-Deflated alternative.
- Current BootImage activation regressed the same-binary primary row by 3.50%
  to 3.58%, added 17.13% to 18.78% instructions, and raised peak RSS by 10.89%
  to 11.46%. Production bundles no longer attach it. Deterministic producer
  and carriage remain dormant pending cleanup or a separately evidenced
  redesign; do not describe it as an accelerator or extend it on this design.

Startup and process-memory figures remain host-sensitive. The closeout uses a
warm page cache and is not a first-access or public latency guarantee.

## Scheduler scaling

The latest retained Phoenix saturation curve used 32 clients and matched
scheduler counts. It verifies that the serving path scales across schedulers;
the remaining gap to OTP is throughput per scheduler.

| Schedulers | DREAM requests/s | Scale from DREAM +S1 | OTP requests/s | OTP/DREAM throughput |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 1,584 | 1.00x | 45,947 | 29.0x |
| 4 | 7,562 | 4.77x | 139,961 | 18.5x |
| 8 | 11,214 | 7.08x | 183,619 | 16.4x |
| 16 | 13,407 | 8.47x | 202,070 | 15.1x |

This is a saturation diagnostic, not the mixed application-latency gate. The
last complete application basket was recorded on 2026-06-30 in
[app-latency-2026-06-30.md](runs/app-latency-2026-06-30.md); it predates the
v0.7 scheduler and JIT work and must be rerun before publication.

## Distribution

`scripts/perf-dist-throughput.sh` measured small-message round trips between
about 1.15x and 1.46x OTP. The result was sensitive to host noise. Wire-format
coverage across the 64 KiB fragmentation boundary is a correctness test, not a
throughput measurement.

## Rust interop boundary

The latest dedicated native-boundary record is
[native-boundary-2026-07-15.md](runs/native-boundary-2026-07-15.md). It compares
raw and typed gen_servers on the same protocol, records the fiber idle-wake
fix, and profiles the shared monitored-call lifecycle. Use
`just native-boundary-bench` for the maintained smoke measurement. The codec,
resident service, and cross-runtime comparison rules are described in
[Performance at the Rust and BEAM boundary](../rust-interop/15-performance.md).

## Jiffy native path

The current split record is
[Jiffy encode and decode, measured separately](runs/jiffy-split-2026-07-15.md).
At roughly 23 KiB, encode is 1.30x OTP instructions and 1.88x cycles, within the
2x Jiffy guidance. The latest decode follow-up is 4.09x instructions and 4.83x
cycles. Batching parser phases to the existing scheduler-slice limit reduced
the current-tree 23 KiB row by 12.31% in instructions and 17.07% in cycles.
The earlier small-call loaded-module lookup problem is fixed; current profiles
point to general term construction, result ownership, and GC live-box tracking.
The old combined Jiffy ratio predates the direct parser and should not be used.

## Application compiler workload

The current instruction baseline is in
[Elixir compiler correctness baseline](runs/elixir-compiler-correctness-baseline-2026-07-16.md).
EEx-200 retires 81.174 billion instructions and Plug.Debugger retires 287.154
billion after switching the collector's private pointer sets to deterministic
pointer-key hashing. That removes 1.34% and 3.05%, respectively, from the
post-correctness baseline.

The earlier 3.982-second EEx and 15.85-second Plug medians predate real
system-task execution and physical-word arena accounting. They remain useful
history in [the closure ownership run](runs/elixir-compiler-closure-borrow-2026-07-15.md),
but are not current runtime baselines. Compiler throughput remains an open
release concern rather than a performance claim.

## Open performance work

The current measured gaps are:

- process and message machinery in ring and gen-server workloads;
- term construction and copying in ETF, list socket delivery, and counters;
- Jiffy decode term construction, result ownership, and GC live-box tracking;
- bytecode/JIT coverage in binary parsing;
- a fresh mixed-application latency run on the v0.8 codebase; and
- a release rebaseline after the Rust interop surface settles.

Implementation work belongs in [the backlog](../process/backlog.md). Experiment
notes should explain a measured decision; this page should remain a compact
description of the latest baseline.
