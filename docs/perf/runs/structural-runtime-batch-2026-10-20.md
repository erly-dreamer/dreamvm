# Structural runtime batch

The integrated structural batch reduces child CPU by 71.800% and user-mode
instructions by 89.575% on the same bounded gen_server workload. Peak RSS
increases 1.704%. This qualifies the combined source batch on this input,
including startup and teardown. It does not establish recovery of the
original 300,000-call row or the full historical performance basket.

## Products and method

Both products are ordinary default-allocator CLI release executables, without
allocation observation, test-observability or extra `RUSTFLAGS`. Both build
with `CARGO_BUILD_JOBS=2 cargo build --release -p dreamvm-cli`, Rust 1.95.0
and erly `5f1f01c08dc2b72d8aa4e69e57e91d69a022487e`.

| Product | DREAM source | Executable SHA-256 |
| --- | --- | --- |
| Baseline | `988aef1b95db194225e5d60b9648efed1ec908f8` | `65c0edfc60aeb0fbaf9bbd9c4160b87b46743356579431ebda9d1669d4f70580` |
| Candidate | `2edba4880bbfb5d44174a616f83c8f6931a0c3d6` | `5b47bdf3b183762847bdf8b112978377f5cbda70fb4d3e9797f55e672957bbb5` |

These are the frozen ordinary control products from the initial and refined
message-copy campaigns. Neither selected executable enables the rejected
message-copy scratch feature. The candidate includes retained native frame
banks, synchronous relation consumers, the selected binary reader and the
intervening runtime fixes. Later retained external callers and fenced ETF
encoding are absent. No individual-change attribution follows from this
comparison.

The [raw artifact](structural-runtime-batch-2026-10-20.json.zst) retains both
freeze manifests, executable hashes, wrappers, exact commands, every sample
and CPU snapshots. All 42 fixture hashes match between products, and the
wrapper sources are byte-identical. Both execute `ping_pong_bench:run/1` at
30,000 rounds, check exact stdout `30000` followed by a newline, and emit
`work_digest=gen-server:30000`. Every sample agrees.

The host is an AMD RYZEN AI MAX+ 395, CPU 8 with SMT sibling 24 and the
powersave governor. Builds, tests, formatting and fixture compilation stop
for timing; source work continues. The campaign's process and CPU snapshots
retain the precondition evidence. A continuous one-second series observes
3.966% whole-host activity including the workload, 98.096% on CPU 8 and
0.064% on sibling 24.

`scripts/perf-fixed-compare.py` runs seven A/A pairs and seven interleaved
A/B pairs, preceded by warmups. It records user-mode instructions and cycles,
wait4 child user plus system CPU, peak RSS and checked output. Hardware
counts also include the observation wrapper; child CPU includes process
setup and teardown. No allocation-count or VM-owned-byte observation runs.

## Results

| Metric | Baseline median | Candidate median | Change | A/A change |
| --- | ---: | ---: | ---: | ---: |
| Instructions | 159,109,315,107 | 16,586,964,062 | -89.575% | +0.000% |
| Cycles | 30,369,075,143 | 8,098,499,480 | -73.333% | +0.144% |
| Child CPU, ms | 6340.877 | 1788.142 | -71.800% | +0.258% |
| Peak RSS, KiB | 149,968 | 152,524 | +1.704% | +0.101% |

CPU ranges are disjoint: 6312.543-6355.966 ms versus
1773.981-1814.887 ms. All seven candidate samples use less CPU than their
paired controls. The median paired change is -71.866%, with a 95% bootstrap
interval of -71.984% to -71.525%. The interval uses 5,000 resamples of paired
percent changes, seed 20261020, and sorted order statistics 125 and 4874
(zero based). Instructions and cycle ranges are also disjoint.

RSS increases by 2556 KiB at the medians. Its ranges are disjoint,
149,060-151,544 KiB versus 152,200-154,876 KiB. This is a process peak,
not a retained-owner, allocation-origin or VM-owned-byte measurement.

## Decision and limits

Accept the combined batch's clear gain on this bounded workload, retaining
its measured RSS cost. The result is about 3.55 times faster by whole-command
child CPU. It neither assigns the gain to a particular mechanism nor
qualifies later source changes. Do not multiply this ratio by earlier
campaign ratios or extrapolate it to the original benchmark basket. Those
inputs, fairness and scaling still require their own matched measurements.
