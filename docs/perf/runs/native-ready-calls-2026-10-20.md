# Ready native external calls

Ready native calls reduce whole-command child CPU by 35.868% and user-mode
instructions by 26.023% on a fixed recursive cross-module workload. CPU ranges
are disjoint across seven interleaved pairs. This qualifies the scoped Rust
driver's ready-callee path, not generated machine links or recovery of the
original benchmark basket. Fenced ETF encoding is absent from these products.

## Products and method

Both products are ordinary default-allocator CLI release executables, built
with `CARGO_BUILD_JOBS=2 cargo build --release -p dreamvm-cli`, Rust 1.95.0
and erly `5f1f01c08dc2b72d8aa4e69e57e91d69a022487e`. Neither enables
test observation or extra `RUSTFLAGS`. Their Cargo.lock hashes match.

| Product | DREAM source | Executable SHA-256 |
| --- | --- | --- |
| Baseline | `696c4a5505d2eb227ac261317479b86c5ce3da12` | `683404cbfb11a52deafe88a788ee499e34d4381468ed87aee24dfa850cf3c124` |
| Candidate | `ad30255ed6d1af054b9edecd2c80d14dbd35a4bc` | `c6c03a7e6e86bf6c76fbcc6ee7f12aca831d9113f6c17daf61e0e8f0d7cc9f01` |

The baseline already retains recursive native callers. The candidate adds
ready-callee admission within the same scoped driver, including the trace
frontier, pending-control refusal and exact retry-debit corrections. It keeps
ordinary generation, observer and post-lease retirement authorities. Later
quiet-refill verification changes are absent.

The committed `jit_nested_external_a` and `jit_nested_external_b` fixtures
alternate non-tail `descend/1` calls. An Erlang driver repeats depth 16 for
5,000 rounds and accumulates every returned value. Each process must print
exactly `80000` followed by a newline; the wrapper then emits
`work_digest=native-ready:5000:16:80000`. The small driver is compiled with
the pinned OTP 29.0.5. The existing real-scheduler test independently verifies
positive ready transfers and only one cold generic callsite hit on these
modules. This workload is a focused consumer, not a historical recovery row.

The [raw artifact](native-ready-calls-2026-10-20.json.zst) retains executable
freeze manifests, wrappers, fixture sources and bytes, hashes, harness sources,
exact commands, every sample, and host observations. It also retains the
original external-call control below. All sample outputs agree.

The host is an AMD RYZEN AI MAX+ 395, CPU 8 with SMT sibling 24 and the
powersave governor. No builds, tests, formatting or fixture compilation run
during timing; agents continue source work. A continuous one-second series
observes 3.757% whole-host activity including the workload, 88.827% on CPU 8
and 0.000% on sibling 24.

`scripts/perf-fixed-compare.py` runs warmups, seven A/A pairs and seven
interleaved A/B pairs. Hardware counters include the observation wrapper;
wait4 child CPU and peak RSS include process setup and teardown. No allocation
count or retained-owner measurement runs.

## Results

| Metric | Baseline median | Candidate median | Change | A/A change |
| --- | ---: | ---: | ---: | ---: |
| Instructions | 5,098,155,459 | 3,771,444,922 | -26.023% | -0.013% |
| Cycles | 2,630,812,437 | 1,699,433,975 | -35.403% | +0.243% |
| Child CPU, ms | 555.730 | 356.399 | -35.868% | +0.520% |
| Peak RSS, KiB | 139,136 | 139,052 | -0.060% | +1.244% |

CPU ranges are disjoint: 546.976-565.294 ms versus 354.918-367.788 ms.
Every candidate sample uses less CPU than its paired control. Median paired
CPU change is -35.126%, with a 95% bootstrap interval of -36.037% to
-35.062%. The A/A paired median is +0.076%, with an interval of -0.114%
to +0.872%. Intervals use 5,000 resamples, seed 20261020, and sorted order
statistics 125 and 4874 (zero based). RSS ranges overlap; no memory saving
is established.

## Original external-call control

The unchanged 5,000,000-round `jit_callext_a:run/2` workload returns
`12500002500000`. Its tiny `jit_callext_b:add/2` callee is deliberately
declined by native nomination policy, so it does not exercise ready-callee
admission. Its real-scheduler short-leaf test pins that policy.

Seven A/A and A/B pairs give 235.037 ms versus 230.508 ms child CPU
(-1.927%), cycles -1.177%, and instructions +0.103%. A/A CPU changes
+0.446%. This records the small instruction cost on an unaffected path;
the timing difference is not attributed to the new ready mechanism. It
does not establish recovery against the historical executable or pinned OTP.

## Decision and limits

Retain the ready path's clear gain on the actual recursive native consumer,
with its ordinary-path instruction cost recorded. This is about 1.56 times
faster by whole-command child CPU on that input. Exact stack, reductions,
GC, trace publication, signal refusal and retirement have separate focused
semantic controls; they are not inferred from timing.

The result does not qualify allocation savings, other native products,
generated link cells, helpers, fenced codecs, the later quiet-refill change,
or the full performance basket. Do not multiply it by earlier campaign gains.
