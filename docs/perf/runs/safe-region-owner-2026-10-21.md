# Safe RegionSet physical owner selection

Select the simpler safe RegionSet owner. The ordinary CLI candidate improves
child CPU on the measured fixed work, while retaining a material whole-worker
memory cost for float-heavy receivers: +9.727% median paired PSS at 50K.
This accepts that measured cost; it does not qualify original-basket recovery.

The source cut removes the raw RegionSet kernel in favor of a safe core,
initialized buffers and typed cold seats. It retains one logical owner, exact
roots, heap-copy ingress and the replacement collector. It does not establish
preserving Minor or S5 completion.

## Frozen products and method

| Product | Source | Tag | Executable SHA-256 |
| --- | --- | --- | --- |
| Baseline | `ded6c3135a88e98c0ffa157823edeaf5a6c887af` | `perf/safe-owner-physical-baseline-2026-10-21` | `4cafc272baaba55dcf127a695f9fb05230a8b0c9ace090002949f4d55e4880ca` |
| Candidate | `53bc92b676e8222a77f324d2ffabf9a52df745d5` | `perf/safe-owner-physical-candidate-2026-10-21` | `9d0bba6ffcfd3aa348868646694332f2e6fdf4296d63bb665b967c03b261359d` |

The [raw packet](safe-region-owner-2026-10-21.json.zst) retains the frozen
identities, commands, correctness outputs, accepted records and failed attempts.
Both products use Rust 1.95, opt-level 3, debug assertions and overflow checks
disabled, and erly
`5f1f01c08dc2b72d8aa4e69e57e91d69a022487e`. CLI features are
`alloc-jemalloc, default, embedded-elixir, embedded-otp, embedded-source`;
Term has no features and the allocator has `default, jemalloc`. Neither product
enables observers or experiments. Runs use CPU 8, SMT sibling 24, powersave,
and identical committed BEAM fixtures under pinned OTP 29.0.5.

## Fixed-work CPU

The completed packet is cache2 `tmp/safe-owner-cpu-screen/run-1`. All nine
A/B/OTP correctness checks and all 90 records are valid. Each case has seven
A/A and seven interleaved A/B pairs plus one warmup per product. CPU is actual
CLI-child wait4 user plus system time, including startup; RSS is also the
actual child. Instructions and cycles include the existing Python wait4
supervisor. Every A/B CPU pair improves in each case.

| Case and exact result | Baseline CPU ms | Candidate CPU ms | CPU | Instructions | Cycles | A/A CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| fib(37), `24157817` | 831.356 | 807.769 | -2.837% | -2.945% | -2.846% | +0.195% |
| sum of 100 aot_run consprobe(20000), `2000000` | 1795.252 | 1704.534 | -5.053% | -4.577% | -4.906% | +0.026% |
| closure(100,128), `{ok,131110400}` | 709.265 | 676.321 | -4.645% | -4.221% | -3.905% | +0.008% |

CPU milliseconds are product medians; percentage columns are ratios of
product medians. These fixed-work gains are not original-basket recovery.

## Receiver density

The completed packet is cache2
`safe-owner-density-ded6-vs-53bc-10k50k-qualified`. It retains 48 valid packets:
two baseline-control packets and seven A/B pairs per payload, each at 10K and
50K workers with pinned OTP. These supply 192 accepted runtime observations.
Two pressure-invalid attempts remain retained and excluded as whole packets.
Float and mixed payloads are generated inside each receiver (256 floats or
64 mixed tuples). Each receiver performs one full collection before readiness
and another after its payload probe. Identity does not rely on
`process_info(Pid,messages)` copies.

Per-worker memory is the same process's target-population reading minus its
zero-worker reading, divided by the worker count. PSS is proportional set size.

| Payload | Baseline PSS KiB/worker at 50K | Candidate PSS KiB/worker at 50K | Median paired PSS change at 10K | Median paired PSS change at 50K |
| --- | ---: | ---: | ---: | ---: |
| Empty | 70.66984 | 70.83344 | +0.128% | +0.229% |
| Floats | 103.75528 | 113.88496 | +4.605% | +9.727% |
| Mixed | 99.75904 | 100.60208 | -1.783% | +0.845% |

The float 50K paired range is +9.355% to +10.083%, with A/A +0.131%.
This is a material whole-worker retention cost when holding 256 floats, not
an isolated float-object size measurement. Mixed 50K ranges from -0.484% to
+0.922% and changes sign across counts; it is near flat and establishes
neither a saving nor noninferiority. Each payload/count has only one memory
A/A comparison, which is not a robust noise bound. RSS, private memory and
high-water memory changes closely track PSS; anonymous memory is nearly the
same.

## 100K viability

All six A/B payload cells reach 100K workers in valid observations. Each
payload has only one accepted A/B pair, with a matching pinned OTP observation
for each arm. The values below establish scoped viability, not a repeated
cost comparison. This phase uses a separate configured 16 GiB cap while
retaining the unchanged 25% headroom,
PSI, swap, cleanup and address-space guards. Empty A/B pass in the first
16 GiB phase after four earlier baseline pressure failures. The final float
baseline passes on its first attempt; the candidate passes on final attempt
three, after five original, twelve continuation and two final pressure-failed
attempts. Every failed attempt remains retained.

| Payload | Baseline PSS KiB/worker | Candidate PSS KiB/worker | Baseline-run OTP PSS KiB/worker | Candidate-run OTP PSS KiB/worker |
| --- | ---: | ---: | ---: | ---: |
| Empty | 70.68892 | 70.86300 | 2.59516 | 2.59516 |
| Floats | 110.73756 | 114.96356 | 13.28292 | 13.28292 |
| Mixed | 103.88532 | 101.73180 | 21.02324 | 21.04372 |

Both final mixed arms pass on their first attempt. The retained failures and
successful retries are part of the result, not discarded startup noise.

The twelve continuation failures retain an older diagnostic field named
`observed_worker_count` that actually contains total process count. The final
producer separates `observed_process_count` and `spawned_worker_count`. In
older failures, use `control_progress[].spawned` for worker progress; accepted
viability records have the correct population data.

Failed chunks observe roughly 0.8 GiB MemFree despite 101 to 104 GiB
MemAvailable. Whole-attempt records include kswapd file reclaim, compaction
and THP fallback; these observations do not prove an exact cause. Repetition
changes and prepares host state. Eventual valid 100K viability therefore does
not establish cold-host reliability or an unbiased 100K cost comparison.
No budget, OOM or swap failures are observed in the supplied record.

The safe physical owner is selected with the measured float-heavy density
cost visible. This is a maintainer-only implementation change with no public
API effect. The replacement collector remains selected. Preserving Minor,
full S5 qualification and whole-runtime performance recovery remain open.
