# ETF scalar work removal qualification

Status: Accepted

The atom candidate counts codepoints only inside the Latin-1 branch, removing
the discarded pass on minor-0/1 UTF-8 fallback. The float candidate admits the
fixed legacy tag-plus-field width in size-only mode after finite validation,
removing formatting and two discarded strings. Finite e20 notation needs at
most28 characters: optional mantissa sign1, mantissa22, exponent marker1,
exponent sign1 and at most3 exponent digits. The existing31-character field
cannot reject a finite value. Ordinary float formatting remains unchanged.

Default-feature release executables, CPU2, one million scalar operations per
leg, seven alternating A/A pairs followed by seven alternating A/B pairs.
The same private workload validates independent generic ETF bytes and widths
before timing, and black-boxes full results. `scripts/perf-fixed-compare.py`
checks equal digests, counter units and >=99.5% scheduling and records host
CPU counters around every leg. The window was mostly idle with no Rust/workflow
compilation; brief podman starts remain visible in environment snapshots.

| Workload | A/A CPU % | A/B instructions % | A/B cycles % | A/B CPU % |
| --- | ---: | ---: | ---: | ---: |
| atom-first | +0.067 | -43.381 | -16.860 | -16.216 |
| atom-last | -0.265 | -13.919 | -9.532 | -9.378 |
| atom-latin | -0.313 | -1.588 | +0.715 | +0.757 |
| atom-short | -0.134 | -0.283 | -0.087 | -0.512 |
| atom-v2 | +0.568 | -1.443 | +0.218 | -0.378 |
| float-size-v2 | -0.551 | +0.435 | +0.070 | +0.000 |
| float-size | -0.121 | -98.252 | -97.942 | -97.883 |
| float-wire-v2 | -0.144 | +0.176 | +0.070 | +0.144 |
| float-wire | -0.101 | +0.325 | +0.198 | +0.084 |

First/last non-Latin-1 names improve both work and CPU time. The maximal
Latin-1 boundary retains the same two scans with changed ordering: CPU median
+0.757%, ranges 346.75–351.01 and 349.04–356.72 ms. This small boundary trade is
retained explicitly; short/default names are comparable or better. The simpler
UTF-8 fallback removes unnecessary work without a cache or new representation.
Legacy float-size queries improve about 98%, and ordinary/V2 control medians
remain comparable: ordinary float CPU +0.084% with overlapping 696.34–702.73 and
698.95–702.12 ms ranges; V2 size CPU unchanged and wire CPU +0.144%, both with
overlapping ranges. Acceptance uses the current code and observed trade, without
an arbitrary minimum gain or a claim that every control improves.

The [packet](etf-scalar-accepted-2026-10-14.json) retains every sample, binary
digest, exact command, input count, A/A range and host evidence. Both candidates
were frozen before their first run; the unchanged scalar helpers remain in the
current code. Later buffer-handoff work does not alter these scalar algorithms.
Replay the named frozen executables using `scripts/perf-fixed-compare.py`
with `DREAM_ETF_PERF_CASE=<case>`, `DREAM_ETF_PERF_ITERS=1000000` and
`-- --ignored --exact selected_encode::perf::scalar_encoding --nocapture`.

Validation covers minor versions 0/1/2, maximal Latin-1/UTF-8 names, signed zeros,
subnormal and maximal finite values and nonfinite rejection. Current 43 ETF tests
and affected-crate clippy pass; the pinned-OTP ETF-family/options/errors and
local/iovec runtime differentials also pass. Fresh-eyes correctness and final
trade review have no blocking concern. F10 and F11 are resolved.

Documentation effect: private work removal and maintainer measurement evidence;
no public behavior/API change. Prior loaded-host records retain their original
limitations and are not pooled into these medians.
