# ETF scalar audit measurement setup

Source labels in this record are historical lookup keys. The local experiment
branches and tags were removed after consolidation. The [frozen source
inventory](../experiments/audrey-source-snapshots-2026-10-14.json) maps them to
exact revisions retained in the history of `audrey-improvements-20261013`.

Status: Loaded-host smoke; no quiet-host acceptance

Two candidates have correctness and loaded-host counter comparisons; neither
has quiet-host acceptance. The pending audit findings remain open.

The atom candidate counts Latin-1 characters only after representability succeeds.
The float candidate admits the fixed legacy width directly in counting mode after
finite validation. Its wire-emitting formatter is unchanged.

Both sides use default-feature release unit-test executables built with
`cargo test --release -p dreamvm-etf --lib --no-run`. The private workload uses
one million scalar encodes per process, checks bytes and sizes against erly ETF,
and checks finite boundaries and nonfinite refusals. Measurements pin CPU 2,
use seven alternating A/A pairs followed by seven alternating A/B pairs, and
retain instructions, cycles and task-clock medians. No counter row scheduled
below 99.5 percent is accepted. Counters include test startup and boundary checks.

Other projects were running parallel Rust builds and tests throughout this run.
A/A CPU drift reaches 4.47 percent on the legacy float size row. These timings
are smoke evidence and do not establish a quiet-host or application-level gain.

| Workload | A/A instructions % | A/A cycles % | A/A CPU % | A/B instructions % | A/B cycles % | A/B CPU % |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| atom-first | +0.000 | +0.034 | -0.493 | -43.381 | -16.835 | -16.833 |
| atom-last | +0.000 | -0.071 | +1.229 | -13.919 | -9.546 | -8.283 |
| atom-latin | +0.000 | -0.032 | -0.831 | -1.588 | +0.316 | +0.217 |
| atom-short | -0.000 | -0.194 | -0.686 | -0.283 | -0.851 | -1.086 |
| atom-v2 | -0.000 | -0.095 | -0.636 | -1.443 | +0.480 | -0.060 |
| float-size | -0.000 | +0.019 | -4.474 | -98.252 | -97.947 | -97.846 |
| float-size-v2 | +0.000 | -0.033 | -0.050 | +0.435 | +0.074 | +0.341 |
| float-wire | +0.000 | -0.015 | +1.048 | +0.325 | +0.137 | +0.271 |
| float-wire-v2 | +0.000 | +0.025 | -0.129 | +0.176 | +0.183 | +0.414 |

The [raw counter packet](etf-scalar-audit-2026-10-14.json) retains every
sample, executable digest, environment input and invocation. The workload is
`selected_encode::perf::scalar_encoding`; use `scripts/perf-fixed-compare.py`
with `DREAM_ETF_PERF_CASE` and `DREAM_ETF_PERF_ITERS=1000000` to replay it.

Source tags `perf/etf-scalar-audit/baseline`, `perf/etf-scalar-audit/atom` and
`perf/etf-scalar-audit/float` retain the three builds. Float comparisons use the
atom candidate as their baseline so each comparison changes one decision.

ETF formatting, 36 normal tests and clippy pass. Fresh-eyes review covers the
two candidates, workload guards and counter parser. The ignored driver runs
explicitly under perf; no workspace sweep was run.
