# Runtime basket refresh, 2026-10-22

The published product remains above the selected pre-C1/C3 historical CPU
reference on every measured command. Recent structural improvements recover a
large part of the intermediate regression, but do not establish historical
recovery. This campaign refreshes CPU commands, not the complete subsystem,
application, startup, memory-density or scheduler-scaling basket.

## Products and historical authority

The [performance plan](../../plans/otp-performance-gap-closure.md) selects the
coherent [August 2 default](v0.8-full-baseline-2026-08-02.md), including its
retained native counter lowering. Use that product rather than per-row minima
from incompatible historical builds. The
[historical summary](pre-c1-c3-baseline-summary.md) preserves the original
measurements and later followups.

| Identity | Historical reference | Current published product |
| --- | --- | --- |
| DREAM source | `1461a5bf5709fbff8ef985ed188cf004e5c6d568` | `c7ce2ed5d58186475ffbbbbf86b7417f09d890c5` |
| erly source | `9fdd1a60d8cc555a267cdb044780d63b4ceef442` | `76b9f48a2cfbeb146241be1eaab4dcd58ecaa6f4` |
| Rust | 1.94.0 | 1.95.0 |
| Embedded OTP | 29.0.1 | 29.0.5 |
| CLI features | default, unsafe-arena, unsafe-jit, embedded-otp, embedded-elixir, embedded-source, alloc-jemalloc | default, embedded-otp, embedded-elixir, embedded-source, alloc-jemalloc |
| Executable bytes | 141,297,320 | 202,577,472 |

Both are ordinary optimized release CLI products, without test observation or
profiling instrumentation. The historical side is reconstructed from archived
DREAM and erly source with its original toolchain and locked dependencies. Its
SHA-256 is `7eb948f81e2e296b3cff272468094079cb5f117927e16c540c7d0bd78db86c70`;
the current executable is
`5aa2106c68645886917e84bb1b8aee1bfb8523d06f311300e6b47734a6d2d0be`.

The original August executable was unavailable. Its recorded SHA-256,
`7d6785184d620936bb8c493f5f30543e4fa39e694c5e01707de57017375d39b0`,
is not reproduced. These are new same-host measurements of the historical
source/build class, not a claim to reproduce original absolute numbers.
Toolchain, dependencies, embedded OTP and runtime composition differ between
products. This comparison measures their combined cost, not an isolated C1/C3
counterfactual. Historical reduction inaccuracies do not become correctness
authority: the current pinned OTP remains the semantic oracle.

The current product includes only published source at the identity above.
Unpublished literal-import, map-iterator, bounded-query and receive visibility
work is absent. Documentation effect: maintainer measurement only.

## Method and confidence

The host is an AMD Ryzen AI Max+ 395. Timed processes use CPU 8, with sibling
24 verified and the powersave governor unchanged before and after the run.
Orchestration uses CPU 0. Agents hold builds, tests and other CPU work during
timing. Before each case, the driver rejects concurrent Cargo, compiler,
nextest, DREAM and OTP workload processes. One-second host CPU/load samples,
periodic process lists and each leg's CPU snapshots are retained. The primary
run retains 694 host samples: one-minute load spans 1.21 to 2.57 on the
32-logical-CPU host, and sibling 24 uses about 0.07% CPU over the campaign.

Each command has symmetric warmups, seven A/A pairs and seven alternating
interleaved A/B pairs. Every sample must produce the complete expected stdout.
Fresh stock OTP 29.0.5 checks produce that same stdout for every input. Each
child has a 90-second bound with process-group cleanup; all primary commands
complete. The unchanged retained fixtures and the full authored controls are
listed with their arguments and hashes in the raw packet.

CPU is direct DREAM child user plus system CPU from `wait4`. Peak RSS is that
same child's maximum resident set. Both include startup, loading, execution
and shutdown, with no boot subtraction. Hardware instructions and cycles are
user-only perf counters around the Python wait4 wrapper and inherited DREAM
child; they include common wrapper work. Perf task-clock has that broader
scope too and is not the CPU column. Counters must be scheduled at least
99.5% of their requested interval. Do not mix these totals with the old
startup-subtracted DREAM/OTP ratios.

The A/A median CPU differences span -1.97% to +0.34%. Sixteen primary CPU
ranges are disjoint between products, all with higher current cost. Mutual
recursion has overlapping initial ranges and gets an independent larger
confirmation below. Hardware instruction counts also increase on all primary
commands. The large losses are clear without extending every command.

## Historical comparison

Values are A/B medians. Cost is current divided by historical, so 1.00x is
parity and a larger value is worse. RSS is whole-command peak, not live heap,
per-process density or retained allocation. Different embedded bundles and
executable sizes contribute to it.

| Workload | Historical CPU (s) | Current CPU (s) | CPU cost | Instruction cost | Historical / current RSS (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: |
| External call, 5M | 0.04720 | 0.17024 | 3.61x | 2.85x | 76.79 / 106.25 |
| Append call, 5M | 0.03660 | 0.28256 | 7.72x | 8.35x | 77.01 / 105.86 |
| Counters, 4 x 500K | 0.12654 | 0.27207 | 2.15x | 1.88x | 76.84 / 107.33 |
| ETF, 500 | 0.75307 | 7.86248 | 10.44x | 13.48x | 81.44 / 116.13 |
| Parser, 1 MiB x 20 | 0.24068 | 1.17430 | 4.88x | 3.90x | 87.57 / 113.37 |
| Ring, 1,000 x 750K | 0.91287 | 4.00005 | 4.38x | 3.64x | 76.60 / 173.15 |
| gen_server, 300K | 3.10426 | 15.43412 | 4.97x | 3.56x | 152.42 / 129.14 |
| Fibonacci, 37 | 0.14471 | 0.21670 | 1.50x | 1.30x | 76.41 / 105.88 |
| Counters, authored 4 x 3M | 0.64582 | 1.13285 | 1.75x | 1.68x | 76.70 / 107.48 |
| Ring, published 1,000 x 100K | 0.14507 | 0.67789 | 4.67x | 3.93x | 76.01 / 173.36 |
| gen_server, published 10K | 0.13608 | 0.61935 | 4.55x | 3.64x | 79.55 / 106.80 |
| Fibonacci, published 35 | 0.07008 | 0.14024 | 2.00x | 1.52x | 76.66 / 106.01 |
| Parser, authored 1 MiB x 200 | 2.16639 | 10.71925 | 4.95x | 3.81x | 98.50 / 113.36 |
| Mutual recursion, authored 40 | 0.60805 | 0.64677 | 1.06x | 1.16x | 77.00 / 105.93 |
| Tail chain, authored 100M | 0.12341 | 0.14846 | 1.20x | 1.25x | 76.29 / 105.71 |
| External call, authored 100M | 0.47073 | 1.53107 | 3.25x | 2.49x | 77.04 / 106.01 |
| Append call, authored 200M | 0.55653 | 7.57057 | 13.60x | 9.50x | 76.79 / 106.27 |

The independent mutual-recursion confirmation uses 21 A/A and 21 A/B pairs.
Historical/current CPU medians are 0.60229 / 0.64665 seconds
(+7.37%), with A/A median difference
+0.04%. Historical CPU ranges from 0.59271 to 0.61760 seconds and current
from 0.63954 to 0.68739 seconds, with no overlap. Its 59 host samples record
one-minute load from 0.59 to 1.02 and about 0.09% CPU on sibling 24. These
samples remain separate from the primary table; neither campaign is replaced
or pooled.

Ring's whole-command RSS rises from 76.60 to 173.15 MiB. The long gen_server
command falls from 152.42 to 129.14 MiB. These workload-dependent peaks do not
establish general memory recovery. This run checks result agreement, not exact
reduction parity or full lifecycle acceptance.

## Secondary progress since the intermediate product

A separate comparison against the October 20 ordinary release product uses
DREAM `988aef1b95db194225e5d60b9648efed1ec908f8`, erly
`5f1f01c08dc2b72d8aa4e69e57e91d69a022487e`, Rust 1.95.0 and executable
SHA-256 `65c0edfc60aeb0fbaf9bbd9c4160b87b46743356579431ebda9d1669d4f70580`.
It completes the seven commands below under the same seven-pair method. The
driver is then deliberately stopped between cases to prioritize the historical
reference; it is not a completed second seventeen-command campaign.

| Workload | CPU change | Instruction change |
| --- | ---: | ---: |
| External call, 5M | -38.38% | -48.16% |
| Append call, 5M | -6.28% | -16.43% |
| Counters, 4 x 500K | -14.73% | -26.83% |
| ETF, 500 | -84.65% | -88.10% |
| Parser, 1 MiB x 20 | -61.66% | -77.24% |
| Ring, 1,000 x 750K | -0.63% | -5.20% |
| gen_server, 300K | -75.34% | -90.69% |

Ring CPU is approximately flat in this secondary comparison. Its RSS rises
3.25%; long gen_server RSS rises 15.89%. Recent gains therefore do not imply
uniform memory savings. This intermediate product is a progress checkpoint,
not the historical recovery target.

## Retained evidence

The [compressed raw packet](runtime-basket-refresh-2026-10-22.json.gz) contains all timing records,
stdout, fresh OTP checks, exact commands, product/build metadata, source archive
and fixture hashes, host observations, runner and restore source, and the
explicit secondary stop record. The original baseline capture is labeled as
inherited provenance: its older candidate and input describe that earlier
experiment, while the refresh identities and row hashes identify the products
timed here. Binary executables and source archives remain
outside the repository. Packet SHA-256:
`4658d75a6ba2a068273164ff43464966ed43727b22000334ad9f824b2939382e`.
