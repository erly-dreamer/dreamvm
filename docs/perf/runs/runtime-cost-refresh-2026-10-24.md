# Integrated runtime CPU basket, 2026-10-24

Every retained CPU command still costs more than the coherent pre-C1/C3
reference. The published product includes the BIF facts and tuple reads,
physical Old-preserving Minor collection, owned decoding, retained logical
allowance, replay debit and canonical checkpoint corrections. Those delivery
outcomes do not establish benchmark recovery or release acceptance.

## Products

The [historical summary](pre-c1-c3-baseline-summary.md) selects the coherent
August 2 default, including retained native counter lowering. Current pinned
OTP remains the semantic oracle.

| Identity | Historical reconstruction | Published candidate |
| --- | --- | --- |
| DREAM | `1461a5bf5709fbff8ef985ed188cf004e5c6d568` | `5888ba29100caa604a159db8616b07bba66883bb` |
| erly | `9fdd1a60d8cc555a267cdb044780d63b4ceef442` | `28b5acf58fdad2925a9443cb035a42e8a4ac2ecb` |
| Rust | 1.94.0 | 1.95.0 |
| Embedded OTP | 29.0.1 | 29.0.5 |
| Embedded Elixir | 1.20.2-otp-29 | 1.20.3-otp-29 |
| CLI features | unsafe-arena, embedded-otp, embedded-elixir, embedded-source, unsafe-jit, alloc-jemalloc | embedded-otp, embedded-elixir, embedded-source, alloc-jemalloc |

Both products use their ordinary optimized release defaults and locked
builds. Historical unsafe features are confined to the reconstruction.
The candidate has no test-observation, private experiment or profiling features,
and no extra RUSTFLAGS. The historical executable SHA-256 is
`7a75797b69d6d52795ce846179f2a960f2f173e6b7fe42ee7e9f2ad7dc0cd97f`;
the candidate SHA-256 is
`2ae5c4a0105d9d225adad5899ce58bfb947dcb51c0827444b2cc70e294b452df`.

The reconstruction is rebuilt from the recorded source and original toolchain;
it is not the original August executable. Toolchain, embedded runtime and
native composition differ, so this compares product build classes rather than
isolating one C1/C3 change. These are same-host comparisons, not comparisons
with old absolute timings or per-row minima from different products.

## Method

Both sides consume the same frozen fixtures and original inputs below. Current
OTP 29.0.5 supplies the complete expected stdout, including newlines. Every
invocation must match those bytes and exit successfully. The sorted fixture
manifest contains 568 BEAM files; its aggregate SHA-256 is
`ce54fe19316da106e8a5a18f69112c6e7f64551cf83535adb24e2fbafecdfc0b`.

Each command uses symmetric warmups, seven A/A pairs and seven alternating A/B
pairs through `scripts/perf-fixed-compare.py`, with a 90-second process-group
deadline. Builds and tests are stopped, both products use the same verified
core, and orchestration stays on another core. The powersave governor is
unchanged. Raw captures remain outside the repositories.

CPU is the direct child's user plus system time from wait4, including startup
and shutdown. User-only hardware instructions and cycles cover the common
Python wait4 wrapper and inherited child; their scope differs from child CPU.
Counters require at least 99.5% coverage. RSS is the direct child's whole-command
peak, not parked-process PSS, density or live heap occupancy. No boot cost is
subtracted. Reported changes use ratios of each leg's median. Ranges are the observed
minimum and maximum of seven samples per leg, not confidence intervals.

All historical comparisons have complete output agreement and 100% measured
counter coverage. A/A CPU deltas range from -4.32% to +0.70%; the short 5M
append command has overlapping A/A ranges and nearly unchanged instructions,
so its CPU percentage needs that duration caveat. Every historical/candidate
CPU range is disjoint, with higher candidate cost. Weighted SMT sibling busy
time across A/B invocation windows is 0.52% on historical legs and 0.35% on
candidate legs;
coarse short-command tick samples are not standalone quietness estimates.

## Historical comparison

Values are medians. Cost is candidate divided by historical; 1.00x is parity.
These commands retain their original inputs and metric rather than replacing
a slow row with a smaller workload.

| Workload and arguments | Historical CPU (s) | Candidate CPU (s) | CPU cost | Instruction cost | Historical / candidate RSS (MiB) |
| --- | ---: | ---: | ---: | ---: | ---: |
| `ring:run(1000,750000)` | 0.82567 | 3.89050 | 4.71x | 3.74x | 84.52 / 222.35 |
| `ring:run(1000,100000)` | 0.12918 | 0.63612 | 4.92x | 4.07x | 84.38 / 225.59 |
| `ping_pong_bench:run(300000)` | 2.95739 | 15.41406 | 5.21x | 3.64x | 159.20 / 166.84 |
| `ping_pong_bench:run(10000)` | 0.12338 | 0.60297 | 4.89x | 3.75x | 85.11 / 153.41 |
| `callext_bif_loop:run(5000000,[0])` | 0.03048 | 0.26039 | 8.54x | 8.09x | 84.34 / 150.61 |
| `callext_bif_loop:run(200000000,[0])` | 0.53672 | 7.04551 | 13.13x | 9.02x | 84.27 / 148.78 |
| `jit_callext_a:run(5000000,0)` | 0.03996 | 0.15404 | 3.86x | 2.91x | 84.57 / 150.28 |
| `jit_callext_a:run(100000000,0)` | 0.44529 | 1.45444 | 3.27x | 2.50x | 82.80 / 148.45 |
| `subsys_counters:run(4,500000)` | 0.11897 | 0.25308 | 2.13x | 1.93x | 84.68 / 151.69 |
| `subsys_counters:run(4,3000000)` | 0.61506 | 1.07543 | 1.75x | 1.71x | 84.68 / 151.23 |
| `subsys_binparse:run(1048576,20)` | 0.22490 | 1.07234 | 4.77x | 3.75x | 94.96 / 163.10 |
| `subsys_binparse:run(1048576,200)` | 2.06705 | 9.96857 | 4.82x | 3.63x | 106.48 / 160.95 |
| `fib:fib(35)` | 0.06337 | 0.13030 | 2.06x | 1.57x | 84.09 / 149.17 |
| `fib:fib(37)` | 0.13323 | 0.19900 | 1.49x | 1.31x | 84.92 / 149.04 |
| `rec_mutual:mf(40)` | 0.57651 | 0.62872 | 1.09x | 1.16x | 84.45 / 146.98 |
| `jit_tailchain:run(100000000)` | 0.11588 | 0.14412 | 1.24x | 1.28x | 82.12 / 148.81 |
| `subsys_etf:run(500)` | 0.71060 | 5.72238 | 8.05x | 8.45x | 89.80 / 159.08 |

None of these CPU rows reaches historical parity. Mutual recursion is nearest
at 1.09x; append identity at 200M remains furthest at 13.13x. This is a full CPU
basket observation, not qualification of the other historical metric families.

## Progress since the previous measured product

The matched control is the previous measured product, DREAM
`f6ca26c34c1488c13decf2d8089739c59fddbfb3`, with the candidate's erly,
toolchains, embedded runtimes and ordinary release features. Its executable
SHA-256 is
`cbe2ba419820478909ad7b00db7ef31709bc40f82aa2cf0932c332ed76caa333`.
Both campaigns use the same frozen fixtures and full current-OTP stdout checks.
A positive CPU delta means more child CPU time; a positive instruction delta
means more retired instructions. Neither substitutes for the other metric.

| Primary comparison | CPU change | Instruction change | A/A CPU change |
| --- | ---: | ---: | ---: |
| `ring` | -0.26% | +1.83% | +0.33% |
| `gen_server` | +1.58% | +2.46% | +0.93% |
| `append_5m` | +2.28% | -2.59% | -0.25% |
| `append_200m` | -2.87% | -5.10% | -0.22% |
| `etf` | +1.86% | -2.05% | -0.11% |

Long append improves in both CPU and instructions, with disjoint measured
ranges. Ring CPU ranges overlap and its median is near flat. The three small
possible CPU losses received an independent confirmation, each with seven
more A/A pairs and seven more alternating A/B pairs:

| Confirmation | CPU change | Instruction change | A/A CPU change |
| --- | ---: | ---: | ---: |
| `gen_server` | +4.07% | +2.46% | +0.67% |
| `append_5m` | +2.51% | -2.59% | -0.21% |
| `etf` | +1.68% | -2.04% | -0.07% |

These are separate campaigns, not pooled medians or selected best runs.
gen_server consistently executes more instructions, and both CPU medians are
higher, but CPU ranges overlap in each campaign. Its observed CPU loss spans
+1.58% to +4.07%; the exact magnitude remains variable. Short append repeats
its higher CPU median despite fewer instructions. Its primary CPU ranges
overlap; confirmation ranges miss by only 0.010 ms, so treat the approximately
2.3-2.5% increase as a small whole-command regression rather than a throughput
claim. ETF repeats a CPU loss of +1.68% to +1.86%, with disjoint CPU and cycle
ranges in both campaigns despite approximately 2% fewer instructions. Instruction
removal alone does not establish lower runtime cost.

All progress invocations match complete stdout and measured counters have
100% coverage. A/A CPU changes stay below 1% in magnitude. Per-leg load samples
show low, balanced SMT sibling activity, weighted across A/B invocation
windows for these three rows: control 0.270% versus candidate 0.265% in the
primary run, and control 0.237% versus candidate 0.250% in confirmation.
They do not certify an otherwise quiet host; short-command tick resolution
limits isolated utilization estimates. These results qualify the
combined product, not attribution to one accounting, collector or native change.
The regressions remain work to explain and remove; the long-append gain does
not cancel them or establish historical recovery.

## Replay and remaining coverage

Build the candidate with `cargo build --release --locked -p dreamvm-cli --bin
dreamvm`. Use the [quiet-host procedure](../quiet-host-measurement.md), frozen
executables and fixtures, and complete current-OTP output checks. Row labels
specify the original module, entry and arguments. For example, the ring row is
`dreamvm run ring.beam ring:run/2 1000 750000 --pa FIXTURES`; the gen_server row
also needs the frozen OTP helper directory on its code path. Preserve those
inputs and the ordinary product composition when repeating the comparison.

Socket/TLS, compression, timers, application compilation, distribution, boot,
process density and scaling still need their own original-workload evidence.
Whole-command RSS does not close resident-footprint acceptance. Same-pid Rust
and BEAM requests also retain their first/warm, cancellation, reload and mixed
load requirements. SDK owned decoding is a composition boundary and does not
stand in for the VM ETF BIF benchmark.
