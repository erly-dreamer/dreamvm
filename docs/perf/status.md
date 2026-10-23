# Performance status

Performance remains incomplete until DREAM approaches its pre-C1/C3 benchmark
numbers across the original workload basket. Ownership correctness, local
component improvements, and beating a slower OTP row do not establish that
recovery. The [historical baseline](runs/pre-c1-c3-baseline-summary.md) preserves
original measurements and source/build settings. The coherent August 2 product,
including retained counter lowering, is the recovery reference; do not select
per-row minima from incompatible products. Current pinned OTP separately owns
semantic correctness and provides the contemporary performance comparator.

## Latest selected CPU standing

The [October 23 refresh](runs/runtime-cost-refresh-2026-10-23.md) measures five
retained commands on the published ordinary release after slot-request, typed
heap-lender, ordinary occupancy and local MONITOR changes. All five still cost
more CPU than the reconstructed coherent August 2 default. None has recovered
on its historical CPU metric.

| Workload | CPU cost vs historical |
| --- | ---: |
| Ring, 1,000 x 750K | 4.47x |
| gen_server, 300K | 5.08x |
| Append identity call, 5M | 7.97x |
| Append identity call, 200M | 13.24x |
| ETF roundtrip, 500 | 7.69x |

Cost is candidate divided by historical; lower is better. The dated report
binds DREAM, erly, toolchains, embedded runtimes, features, executable hashes,
inputs and counter scopes. Both products use the same frozen inputs and
complete pinned-OTP output checks. The historical side is a source/build-class
reconstruction, not the original August executable. Whole-child CPU includes
startup and shutdown; hardware instructions and whole-command RSS have their
own scopes and do not establish throughput or density recovery.

A separate matched comparison with the pre-batch product finds an ETF win:
25.49% less CPU and 36.00% fewer instructions on the complete roundtrip. Ring
and append are near flat. gen_server costs 4.52% more CPU in the primary run;
a load-monitored independent confirmation finds +3.75%. That regression needs
attribution and further work. Local gains do not add into a recovery claim or
justify hiding a slower row.

The [October 22 refresh](runs/runtime-basket-refresh-2026-10-22.md) remains the
last complete seventeen-command CPU comparison. It found every row above its
historical reference. Its other commands have not been refreshed here; do not
combine frozen products into a claim of current complete-basket standing.

## Remaining coverage

The numerical refresh above covers five CPU commands on its frozen source.
Other CPU rows and original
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
