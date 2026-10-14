# Owned ETF cons storage comparison

Source labels in this record are historical lookup keys. The local experiment
branches and tags were removed after consolidation. The [frozen source
inventory](../experiments/audrey-source-snapshots-2026-10-14.json) maps them to
exact revisions retained in the history of `audrey-improvements-20261013`.

Status: Loaded-host comparison; candidate removed, finding remains open

Inline `Option<OwnedEtfValue>` head/tail seats replace the per-cons two-element
Vec in `OwnedEtfVisitor`. Frame size remains 128 bytes and value size 56 bytes.
The source is numeric selected ownership built through the real process heap,
with construction outside the loop. Each run checks exact generic ETF output
before fixed-work consuming conversions, including proper/improper list tails.

Default-feature release executables, CPU 2, seven interleaved A/A pairs then
seven interleaved A/B pairs, instructions:u/cycles:u/task-clock:u are controlled
by `scripts/perf-fixed-compare.py`. The packet retains every sample, binary
digest, exact iterations, command and equal-work digest. Parallel workflow,
Rust and Java processes were active: timing remains loaded-host evidence.
Large repeatable control regressions accompany instruction increases; the
candidate is removed without claiming a quiet-host application result.

| Workload/variant | A/A CPU % | A/B instructions % | A/B cycles % | A/B CPU % |
| --- | ---: | ---: | ---: | ---: |
| deep-256-cons-loaded | +0.082 | +0.930 | -0.832 | -1.412 |
| list-1-cons-inline-loaded | +0.090 | -0.867 | +10.915 | +10.531 |
| list-1-cons-loaded | +1.748 | -0.867 | +11.080 | +10.529 |
| list-1-cons-root-inline-loaded | -2.259 | -1.850 | +7.719 | +8.512 |
| list-1-cons-visit-inline-loaded | +0.000 | +0.173 | +13.742 | +13.853 |
| list-256-cons-inline-loaded | +0.261 | -19.839 | -7.625 | -4.680 |
| list-256-cons-loaded | +0.263 | -19.839 | -7.588 | -7.681 |
| list-256-cons-root-inline-loaded | +0.868 | -20.116 | -8.203 | -8.710 |
| list-256-cons-visit-inline-loaded | -0.281 | -18.861 | -1.736 | -3.690 |
| list-256-negative-cons-loaded | -0.091 | -19.557 | -7.328 | -7.919 |
| small-1-cons-inline-loaded | -0.062 | +5.251 | +22.798 | +22.174 |
| small-1-cons-loaded | -1.029 | +5.250 | +22.771 | +22.379 |
| small-1-cons-root-inline-loaded | +1.349 | +1.665 | +14.214 | +13.785 |
| small-1-cons-visit-inline-loaded | +0.160 | +9.220 | +21.517 | +22.197 |
| tuple-64-cons-inline-loaded | +0.092 | +7.796 | +26.238 | +26.014 |
| tuple-64-cons-loaded | +0.167 | +7.796 | +26.080 | +25.921 |
| tuple-64-cons-root-inline-loaded | -0.298 | +6.262 | +20.560 | +21.436 |
| tuple-64-cons-visit-inline-loaded | -0.409 | +13.382 | +27.805 | +27.601 |

The unannotated candidate reduces long-list instructions by about 20% but adds
5% for scalar roots and 8% for broad tuples. Disassembly shows append and frame
completion emitted as separate calls where baseline code was inlined. Ordinary
append inlining hints leave results unchanged; a visit hint worsens controls;
forcing root append improves some controls but retains substantial regressions.
All four variants are removed. This rejects the implementations, not the finding.

Source tags `perf/etf-owned-cons-audit/baseline`, `candidate`, `inline`,
`visit-inline` and `root-inline` preserve each coherent boundary. All candidate
kernels use the same private `conv::perf::owned_conversion` driver as baseline;
the candidate additionally contains an unselected malformed-stream unit test.
No runtime feature or dependency changed during these comparisons.

Fresh-eyes review found no correctness concerns in inline seats and confirmed
that inlining would need recovered controls plus code-size/mixed/deep evidence.
The unannotated version passed 38 ETF tests and clippy. Public behavior and API
are unchanged; documentation effect is maintainer performance evidence only.

See [raw measurements](etf-owned-cons-audit-2026-10-14.json). F6 remains open for
a representation or dispatch arrangement that retains scalar/compound costs.
