# Parked bounded-ingress waiting

The selected implementation tries capacity, checks the shutdown gate on Full, yields once and retries capacity once. A second Full enters one retained Tokio reservation and a gate-close observation; a thread waker parks the caller only while both are pending. The original operation stays outside the future and final publication rechecks the same gate. Closure wakes all waiters even with the receiver alive. The original async and try operations retain their contracts.

Selection accepts a concrete resource tradeoff. An admitted blocking API cannot assume that a consumer pause is short: runnable waiting consumes CPU throughout sustained backpressure. Six fixed 200ms pressure rows reduce CPU by 99.683–99.793%. Short four-producer contention instead costs 7.079ms more CPU per 65,536-item component command (+8.990%), 2.389% more instructions, and longer completion after capacity or closure release. Other steady CPU/cycle ranges overlap. This is an owning bounded-ingress component, not VM execution, application throughput or a memory-saving claim.

## Ordinary-library comparison

Both peers came from one clean committed source using normal release owning library and binary (`test=false`, opt3, debug0, assertions/overflow off), identical toolchain/dependencies/native build outputs and only the direct historical parking feature difference. Neither scheduler nor test-observability was linked. The private selector and spin alternative are removed from the selected implementation. The historical matched binaries and complete raw records remain external and immutable.

CPU is wait4 child user+system time, including all worker threads, setup, source validation and teardown. PMUs enclose the Python wait4 wrapper and workload; all 1,080 active readings (720 hardware I/C plus 360 software task-clock) were scheduled 100%. The 720 zero-time inactive hybrid-PMU records were excluded. Twelve rows each contain two warm records, seven A/A pairs and seven interleaved A/B pairs: 360 records total. Fixed CPUs are 2 for one owner and 2–5 for four; populated four has four producers plus one consumer.

| Fixed row | CPU ms A→B | CPU Δ | A/A CPU Δ | Cycles Δ | Instructions Δ | RSS KiB A→B |
|---|---:|---:|---:|---:|---:|---:|
| blocking-1 | 11.100→11.151 | +0.459% | -2.119% | -0.674% | +0.078% | 11816→11816 |
| blocking-4 | 61.195→59.821 | -2.245% | -1.953% | -1.233% | -0.016% | 16904→16948 |
| populated-1 | 10.908→10.997 | +0.816% | +1.275% | -0.576% | +0.076% | 11800→11816 |
| populated-4 | 78.743→85.822 | +8.990% | -0.747% | -2.944% | +2.389% | 11816→11800 |
| async-1 | 20.073→20.175 | +0.508% | -0.154% | +0.099% | +0.808% | 11816→11816 |
| try-1 | 10.913→10.919 | +0.055% | +0.311% | +0.516% | -0.000% | 11816→11816 |
| release-1 | 200.365→0.631 | -99.685% | -0.012% | -82.197% | -48.700% | 11816→11816 |
| release-4 | 790.855→1.638 | -99.793% | -2.643% | -96.618% | -74.576% | 11816→11800 |
| physical-close-1 | 200.325→0.635 | -99.683% | +0.018% | -81.809% | -48.617% | 11788→11816 |
| physical-close-4 | 727.580→1.821 | -99.750% | -0.273% | -96.126% | -71.846% | 11808→11816 |
| gate-close-1 | 200.318→0.632 | -99.685% | -0.001% | -82.267% | -48.526% | 11812→11812 |
| gate-close-4 | 792.875→1.906 | -99.760% | -4.849% | -96.603% | -74.255% | 11816→11816 |

Populated-four CPU ranges are A [76.302,81.054]ms and B [81.747,94.370]ms, disjoint with all seven pairs adverse (+2.282..+17.051%). Instructions ranges are A [201.760,202.958]M and B [205.878,212.451]M, disjoint/all seven adverse. Cycles −2.944% has overlapping ranges. A/A CPU −0.747% overlaps. Blocking-one/populated-one/async-one instruction increases (+0.078/+0.076/+0.808%) are disjoint, while their CPU/cycle ranges overlap. Every pressure row has disjoint favorable CPU/cycle/instruction ranges and seven favorable pairs. All twelve RSS ranges overlap (median changes −16..+44KiB). Full per-phase ranges and paired signs remain in the external raw packet and independent audit summary.

## Completion latency and allocation

These max-producer command medians measure completion after the consumer begins its capacity/close action, not the exact semaphore transition. Actual waiting remains roughly the declared 200ms; lower CPU does not remove that wait.

| Pressure row | Max completion µs A→B (full seven-sample ranges) |
|---|---:|
| release-1 | 11.615 [10.493,13.044] → 14.752 [12.808,24.976] |
| release-4 | 36.730 [30.236,45.678] → 853.661 [646.344,990.978] |
| physical-close-1 | 7.850 [6.486,10.024] → 30.114 [23.296,34.124] |
| physical-close-4 | 8.885 [8.021,130.318] → 281.764 [207.652,306.547] |
| gate-close-1 | 3.840 [3.070,4.041] → 14.725 [11.174,18.052] |
| gate-close-4 | 5.212 [4.351,7.425] → 224.949 [155.016,318.128] |

Six separate heaptrack runs over the same frozen normal binaries retain original operation/source receipts. They are allocation diagnostics, not timing or RSS evidence. Debug0/inlining leaves some attribution unresolved; the raw trace accounts for every allocation.

| Component | Allocation calls A→B | Requested bytes A→B | Peak live bytes A→B |
|---|---:|---:|---:|
| blocking-1 | 65565→65565 | 1728259→1728323 | 677620→677684 |
| release-1 | 48→50 | 85554→85674 | 83221→83253 |
| release-4 | 84→92 | 88605→88893 | 85552→85840 |

Gate backing is 8→40B, while the gate handle remains 8B and sender 16B. The component constructs two gates (layout probe plus actual lane), explaining fixed +64 requested bytes. Pressured candidate profiles add one 24B waker allocation and one 32B first-use Tokio thread-local destructor-registration allocation per fresh producer. This does not prove one TLS allocation on every later send. No fast-path allocation count increase was observed. ELF size is 2,181,672→2,188,504B (+6,832); loaded section totals are 1,407,252→1,411,332B (+4,080).

The earlier immediate-adapter variant had a separate matched populated-four CPU increase of 25.876%; the current +8.990% result is not a direct intervariant speedup measurement. Initial Full can enter the adapter and find capacity on its first poll without parking; actual park counts are not observed. Scheduling/wake attribution is a hypothesis. No threshold tuning or additional policy variant was selected.

## Source and qualification

Measured source: `7e819422cda0633ddcf35dfcb74f9a5fee0eaf88`; tree `427c021b4d8c15be9c6f9e789f34ecc47e449f8e`. Baseline ELF `6fc771cd36819c8a32643208fd7bd013cb2b1a1738b290019496e03872b1cdee`; candidate `75243b1418f73634f9be6da4a91de6a191557b0b677a6434c5947b41c3b6c705`.

At that source the candidate passed 103 node-substrate tests, one doctest, all-target Clippy and normal owning lib/bin Clippy, plus all 24 full fixed-input smokes and six allocation profiles. Earlier default-arm qualification passed 94 tests, one doctest and all-target Clippy. Seven real public SDK blocking-context guard laws passed separately with the original parking mechanism. These source-specific checks are not a claim that the later selector-deletion commit has already passed production qualification.

Full raw timing/build/quiet/source/tool/input/semantic bindings: `/home/dhedlund/dream-slot-1-disk/perf/node-substrate-blocking-ingress-yield-retry-2026-10-15-7e819422c`. Allocation traces and reports: `/home/dhedlund/dream-slot-1-disk/perf/node-substrate-blocking-ingress-yield-retry-alloc-2026-10-15-7e819422c`. No executable, source archive or Git bundle is stored in this repository.

Canonical qualification separately passed all 103 owning tests, one doctest,
all-target Clippy and seven actual SDK blocking-context guards. A fresh normal
release build passed all twelve full fixed-input replays. Its source, profiles,
dependencies and semantic receipts remain in
`/home/dhedlund/dream-slot-1-disk/perf/node-substrate-blocking-ingress-selected-2026-10-15`;
the selected ELF SHA256 is
`42467df92b996c180b93c398e8791a40a920b1cd1f9eb719749e4a4c5e59a217`.
Those replays qualify the selected implementation without adding a new timing claim.
