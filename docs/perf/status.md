# Performance status

Performance remains incomplete until DREAM approaches its pre-C1/C3 benchmark
numbers across the original workload basket. Ownership correctness, local
component improvements, and beating a slower OTP row do not establish that
recovery. The [historical baseline](runs/pre-c1-c3-baseline-summary.md) preserves
original measurements and source/build settings. The coherent August 2 product,
including retained counter lowering, is the recovery reference; do not select
per-row minima from incompatible products. Current pinned OTP separately owns
semantic correctness and provides the contemporary performance comparator.

## Published CPU standing against pre-C1/C3

The [October 22 refresh](runs/runtime-basket-refresh-2026-10-22.md) compares the published
ordinary release product with a reconstructed August 2 historical default,
including its retained counter lowering. That coherent pre-C1/C3 product is
the recovery reference. All seventeen measured commands still cost more CPU;
none has recovered against that historical CPU reference in this frozen
comparison. Recovery remains required. Later correctness checks and local improvements
do not refresh these rows or establish complete basket recovery.
Selected rows follow; the dated record contains all seventeen commands.

| Workload | CPU cost vs historical |
| --- | ---: |
| External call, 5M | 3.61x |
| Append call, 5M | 7.72x |
| Counters, authored 4 x 3M | 1.75x |
| ETF, 500 | 10.44x |
| Parser, authored 1 MiB x 200 | 4.95x |
| Ring, 1,000 x 750K | 4.38x |
| gen_server, 300K | 4.97x |
| Fibonacci, 37 | 1.50x |
| Mutual recursion, authored 40 | 1.06x |
| Tail chain, authored 100M | 1.20x |
| External call, authored 100M | 3.25x |
| Append call, authored 200M | 13.60x |

Cost is current divided by historical; lower is better. The historical binary
is rebuilt from recorded source and its original toolchain, not the original
August executable. Both products run on the same host and frozen inputs.
Whole-child CPU includes startup and shutdown. The dated record retains
hardware instructions, peak RSS, noise controls, output checks and the
larger mutual-recursion confirmation. This refresh covers its frozen published source. Later literal-origin,
iterator and receive-control changes are outside this frozen comparison and
do not change these historical-relative rows. It does not measure the complete
subsystem, application, startup, density or scaling basket.

Against a separate October 20 intermediate product, ETF uses 84.65% less CPU,
parser 61.66% less, and the long gen_server command 75.34% less. Those are
recent progress measures. The historical-relative costs above determine
recovery standing; gains from separate campaigns cannot be added together.

## Remaining coverage

The numerical refresh above covers CPU commands on its frozen source. Original
socket/TLS, compression, timer, application compiler, distribution, startup,
memory-density and scaling workloads still need matched current measurements.
Report CPU, latency, throughput, startup and footprint separately, with the
original inputs and complete output checks. Missing evidence stays open.

The last compiler adapter observation is about 28.27 CPU seconds for rebuild
and 2.53 for no-op; the earlier historical screen records 3.821 and 0.528
seconds. These are separate captures, not a new interleaved pair. Artifact-set
and no-op checks pass, but compiler recovery remains open.

Same-pid Rust calls and native-home receive also need complete first/warm,
nested-call, cancellation, mixed-load, footprint and scaling measurements.
The integrated Rust/mixed 10K and 100K population observation completes its
functional lifecycle, but RSS remains elevated after logical reclamation.
That observation establishes neither physical shrink nor scheduler throughput.

The [recovery lessons](c1-c3-recovery-lessons.md) retain current causes and
constraints. The [performance plan](../plans/otp-performance-gap-closure.md)
and [runtime operation design](../design/runtime-operation-costs.md) own the
next work. Selected component outcomes belong beside their mechanism or dated
comparison; they do not update these numerical standing claims without a new
matched basket.
