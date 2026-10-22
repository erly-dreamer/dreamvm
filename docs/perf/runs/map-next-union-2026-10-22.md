# Incremental map iterator selection

Date: 2026-10-22. Decision: retain bounded union selection for large
incremental `map_next` consumers and retain full snapshots for `maps:keys/1`
and `maps:values/1`.

The targeted commands use 15.506% to 58.501% less child CPU. Larger control
confirmations retain +0.395% ordered, +0.629% keys/values and +0.642% physically
Flat CPU costs. The small-map confirmation includes zero. These small costs
are accepted for the larger incremental gains and the existing consumer split.
No whole-runtime recovery, allocation saving or peak-memory saving is claimed.

## Products and method

This is the owning scheduler's ordinary optimized Jemalloc benchmark, executing
real BEAM fixtures. It is not the CLI product or a native generated-code
benchmark. Native rows retrieve an original runtime persistent value and send
it through Rust ingress to a separate interpreted BEAM receiver. The bulk row
is physically Flat above 32 entries; ordinary large rows are point-grown HAMTs.
The collision workload includes an actual full-hash collision pair among its
associations.

Both builds use `cargo build --release -p dreamvm-sched --bench
snapshot_association --features snapshot-association-consumer
--message-format=json` through mise, in an isolated on-disk target. Their
complete package/features closures match across 380 package-feature rows
(375 distinct packages), without
`test-observability` or allocation counting. Rust, erly, Cargo lock, build
artifacts and executable hashes are retained in the evidence packet.

- Candidate source: `ba75e4f878eb30ca6f56aec8d30561868fed335c`. ELF SHA-256: `35a957af745a0147d458d83b56555730c0cf3e8a7d7ae1ca0580befa65086b58`.
- Baseline source: `6d3beacdfea640064799db8e9cb8434099c53365`. ELF SHA-256: `fe97e7d741c43ed580dc021699fcbf659c5b0c591f548a470c398a38be7e874e`.

The baseline forces only the incremental producer back through its current
full-snapshot fallback. It retains the same ordered point queries, full
enumeration, compound append, alias and receive-control changes. It is not a
reconstruction of the earlier pre-refactor iterator.

The fixed inputs retain 4096 heap cells. Paired correctness smokes start at
one round and increase short controls geometrically until both products use
at least 150 ms child CPU. The resulting per-case rounds are frozen before
timing. Every timed process checks its complete output and digest.

The workload is pinned to CPU 8, with controller CPU 0 and sibling CPU 24
monitored. Both siblings keep the powersave governor. Builds, other tests and
agent CPU work are stopped. The packet retains one-second CPU/load observations,
process samples, before/after topology and raw hardware counters. Initial
campaigns use seven A/A and seven interleaved A/B repetitions. All four controls
then receive independent 21-repetition A/A and A/B confirmations on the same
frozen products. A/A median CPU differences in the reported rows range from
-0.153% to +0.152%.

CPU is wait4 child user plus system time, including setup, checking and teardown.
Hardware instruction/cycle counters cover the perf subtree, including its
small wait4 wrapper. The packet separately retains perf task-clock and process
maximum RSS. CPU intervals use paired percentile bootstrap of the median
B/A ratio with 10000 resamples and seed 20261022. They describe these commands,
not general runtime noninferiority.

## Final results

| Consumer | Rounds | Samples | Baseline CPU ms | Candidate CPU ms | CPU change | CPU 95% interval | Instructions |
| --- | ---: | ---: | ---: | ---: | ---: | --- | ---: |
| Ordinary compound, 4096, next | 1 | 7 | 397.684 | 235.330 | -40.825% | -41.244% to -40.673% | -47.558% |
| Native inline, 4096, next | 1 | 7 | 475.547 | 401.811 | -15.506% | -15.680% to -14.981% | -14.576% |
| Native updated compound, 4096, next | 1 | 7 | 13036.704 | 5410.151 | -58.501% | -58.628% to -58.217% | -36.064% |
| Native collision pair, 4096, to_list | 1 | 7 | 5343.801 | 2740.838 | -48.710% | -48.919% to -48.589% | -30.868% |
| Ordinary compound, 4096, keys/values | 1 | 21 | 248.161 | 249.723 | +0.629% | +0.380% to +0.998% | +0.009% |
| Bulk Flat compound, 4096, next | 1 | 21 | 312.329 | 314.333 | +0.642% | +0.410% to +0.788% | +0.010% |
| Ordinary inline, 32, next | 1024 | 21 | 228.354 | 228.742 | +0.170% | -0.232% to +0.421% | -0.001% |
| Ordinary inline, 33, next | 1024 | 7 | 352.460 | 253.904 | -27.962% | -28.363% to -27.585% | -31.178% |
| Native compound, 1024, ordered | 1 | 21 | 823.912 | 827.164 | +0.395% | +0.259% to +0.573% | +0.001% |

Confirmation rows use their independent samples in this table; targeted rows
use the original seven pairs. Raw initial and confirmation samples are both
retained. Control instruction counts are nearly unchanged; the remaining
small CPU costs are measured costs, not dismissed as host noise. No cause is
attributed to those sub-percent differences without further evidence.

## Rejected routing and correctness

The first candidate also routed full keys/values enumeration through union
selection. The ordered control, whose OTP iterator constructor first calls
`maps:keys/1`, cost +4.395% CPU and +4.847% instructions in 21-repetition
confirmation. Host monitoring remained quiet. The selected implementation
keeps that complete-list consumer on its existing snapshot and canonical
ordering path. This removes the extra instruction work; the final ordered
control retains the smaller +0.395% CPU cost reported above. The entire initial
campaign, source identities, calibration and loss confirmations remain nested
in the packet; that wider routing is not selected.

The affected pinned-OTP map oracle passes enumeration and iterator receipts,
ordered-prefix validation, compound hashing and ordinary tail-call receipts.
The original native-source proof passes all 48 receiver cases across sizes
33/256/1024/4096, key families, Store partitions and retained heaps, without
changing its inputs or deadlines. The actual ordered-query GC and inventory
refusal law also passes. Source-specific logs and commands are retained;
final integrated preflight acceptance is a separate boundary.

The historical-relative product basket is unchanged by this local result.
See [current standing](../status.md) and the
[performance continuation](../../plans/otp-performance-gap-closure.md).

## Evidence

[Raw packet](map-next-union-2026-10-22.json.gz) contains both campaigns, build
and feature identities, source patches, owning benchmark sources, calibration,
commands, raw counters, host observations, functional check logs and analysis.
Packet SHA-256:
`9bf4247bf3c3388392ffff352e51c76661583f5ec03df46bd6ecb17b23fbc237`.
