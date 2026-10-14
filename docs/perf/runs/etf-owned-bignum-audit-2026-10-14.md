# Owned ETF bignum conversion smoke

Source labels in this record are historical lookup keys. The local experiment
branches and tags were removed after consolidation. The [frozen source
inventory](../experiments/audrey-source-snapshots-2026-10-14.json) maps them to
exact revisions retained in the history of `audrey-improvements-20261013`.

Status: Historical loaded-host smoke; accepted by [current-source qualification](etf-bignum-current-2026-10-14.md)

The candidate replaces intermediate u32 digits and num-bigint construction with
one checked, fallibly reserved byte buffer. Little-endian limbs, high-zero
trimming and positive one-digit zero match the existing arithmetic reference.

Real immutable source values are built through the canonical process heap before
the fixed-work loop. Each run checks the converted value against an independent
reference, then consumes 10,000 cloned owners through `owned_to_etf`. Both sides
use default-feature release unit-test executables with the same private workload.
CPU 2 pinning, seven interleaved A/A and seven interleaved A/B pairs, unit checks
and counter scheduling checks use `scripts/perf-fixed-compare.py`.

Parallel Rust and Java workloads were active. CPU drift and short-control noise
prevent quiet-host acceptance; these are source-work and smoke observations.

The first candidate placed conversion inside scalar dispatch. Its unchanged
small/tuple controls gained instructions. The second uses a named private
conversion boundary with no forced compiler attributes; it removes that
instruction increase while retaining the bignum improvement.

| Workload/candidate | A/A CPU % | A/B instructions % | A/B cycles % | A/B CPU % |
| --- | ---: | ---: | ---: | ---: |
| bigint-1 | -2.388 | -19.583 | -11.523 | -6.667 |
| bigint-16-helper | +2.997 | -53.366 | -28.274 | -22.865 |
| bigint-16 | +0.976 | -53.935 | -31.796 | -22.673 |
| bigint-2-negative | -0.290 | -23.690 | -13.917 | -12.463 |
| bigint-256-negative | +0.975 | -85.646 | -78.198 | -73.203 |
| bigint-4096-helper | -0.052 | -90.802 | -86.344 | -86.244 |
| bigint-4096 | +0.021 | -90.807 | -86.337 | -86.208 |
| small-1-helper | -3.763 | -0.331 | +0.713 | +0.515 |
| small-1 | -1.163 | +1.036 | +1.675 | +3.409 |
| tuple-64-helper | -0.294 | -0.370 | +0.380 | +0.221 |
| tuple-64 | +0.180 | +1.817 | +1.128 | +1.707 |

The [counter packet](etf-owned-bignum-audit-2026-10-14.json) retains every sample,
binary digest, input and invocation. Source tags
`perf/etf-owned-bignum-audit/baseline`, `perf/etf-owned-bignum-audit/inline` and
`perf/etf-owned-bignum-audit/helper` identify the builds.

The workload is `conv::perf::owned_conversion`; choose `DREAM_ETF_CONV_CASE`
and `DREAM_ETF_PERF_ITERS=10000`. Numeric, proper/improper list, broad/deep tuple
and small controls are available. Baseline frame size is 128 bytes and value
size is 56 bytes. This conversion does not change either representation.

Fresh-eyes review found no correctness concerns. The source retains normal
consuming-owner retirement and typed allocation refusal. The audit finding is closed by the current-source qualification.
