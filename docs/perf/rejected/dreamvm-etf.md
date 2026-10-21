# Rejected dreamvm-etf performance changes

Source labels in this record are historical and descriptive; implementation
and evidence remain in Git history.

## Inline cons child seats with the existing generic dispatch

- **Idea:** Replace `OwnedEtfFrame::Cons`'s reserved two-child Vec with inline
  optional head/tail values in `conv.rs`, reject excess children in append,
  and destructure both seats during completion. Avoid one allocation per cell
  without increasing the 128-byte frame.
- **Verdict:** slower.
- **Evidence:** 2026-10-14, default-feature release private real-owner driver
  `conv::perf::owned_conversion`, baseline is current generic conversion with
  the separately measured direct bignum helper. Source construction and exact
  ETF assertions precede the fixed loop. CPU 2 on the development hybrid x86
  host; seven alternating A/A pairs then seven alternating A/B pairs per row.
  `perf stat` instructions:u, cycles:u and task-clock:u, >=99.5% counter running,
  equal digest. Parallel workflow/Rust/Java jobs were active, so these are
  loaded-host comparisons and cannot establish application timing. Proper
  list256 instructions/cycles/CPU medians: -19.839%/-7.588%/-7.681%; improper
  list256: -19.557%/-7.328%/-7.919%; list1: -0.867%/+11.080%/+10.529%; scalar7:
  +5.250%/+22.771%/+22.379%; tuple64: +7.796%/+26.080%/+25.921%; deep tuple256:
  +0.930%/-0.832%/-1.412%. Baseline A/A CPU drift respectively +0.263%/-0.091%/+1.748%/-1.029%/+0.167%/+0.082%. Work
  counts are 10000 for long lists/deep, 100000 for list1, 500000 for scalar, 20000
  for tuple64. Both frame sizes 128, value sizes 56. Ordinary append inline hints
  retain the same instructions and regressions. A visit inline hint worsens
  scalar/tuple instructions to +9.220%/+13.382%. Forced root append retains
  scalar/tuple instruction increases +1.665%/+6.262% and cycle increases
  +14.214%/+20.560%, despite list256 instructions/cycles -20.116%/-8.203%.
  The repeated instruction increases and substantial control costs prevent
  adopting these kernels; the finding remains open for another implementation.
- **Source:** Tag `perf-rejected/dreamvm-etf/cons-inline-seats` contains the
  unannotated kernel and malformed-stream test. Variants are saved in
  `perf/etf-owned-cons-audit/inline`, `visit-inline`, and `root-inline`.
  Disassembly shows candidate append/frame completion separate calls, where
  baseline inlined them; neither ordinary nor forced hints restored controls.
- **Reopen when:** A storage/dispatch arrangement removes per-cons allocation
  while retaining scalar and non-list compound costs; qualify mixed/deep cases
  and code size along with quiet-host timing. This rejects these specific
  candidates rather than treating the finding as resolved.

Raw commands, samples, iteration counts, A/A ranges, source tags and digests:
[cons comparison](../runs/etf-owned-cons-audit-2026-10-14.md).

## Preserve default ETF segments through version framing

- **Idea:** Skip the lower ordinary nonlocal/uncompressed flatten in
  `SelectedEtfEncodeStream::finish`, retain the original chunk table and rotate
  a version prefix into it in bounded resume steps. Charge original source
  byte lengths without copying, then let the BIF perform the only byte flatten.
- **Verdict:** superseded. The ordinary duplicate-copy path now uses a
  contiguous-buffer handoff. Loaded-host timings alone did not decide the
  earlier candidate’s rejection; its changed yields/reductions did.
- **Evidence:** 2026-10-14, current lower default framing with buffered binary
  payloads versus preserved segments. Default-feature release test executables,
  CPU 2, seven interleaved A/A pairs then seven A/B pairs, `instructions:u`,
  `cycles:u`, task CPU medians. Workflow tests were active; timings are
  loaded-host comparisons rather than an application claim. The owning private
  `terminal_sink` driver executes real semantic streams plus bounded consumer
  flattening, asserts generic output before loops, and black-boxes full bytes.
  Instruction/cycle/CPU deltas: small1 -20.222%/-9.963%/-9.722%; binary8
  -11.772%/-1.410%/-0.989%; binary1MiB -0.017%/-26.874%/-32.941%; tuple4096
  +12.602%/+4.653%/+3.820%; local4096 +0.023%/-0.677%/+0.098%; compressed4096
  +0.008%/+0.461%/+0.742%; iovec4096 -0.826%/-1.226%/-0.691%. Work counts are
  100000 small/short operations, 10 large binaries, 300 broad tuples and 1000
  local/compressed/iovec operations per leg. Even after lower logical-byte
  charges were restored, n+1 output chunks change BIF chunk-measurement and
  bounded-flatten yields/reductions compared with the original two chunks.
  The benchmark excludes that additional scheduler-dispatch cost. The full
  reduction contract violation independently rejects this kernel. The tuple
  timing regression remains loaded-host evidence, rather than a quiet-host
  performance conclusion.
- **Source:** `perf-rejected/dreamvm-etf/preserved-default-chunks` retains the
  full kernel and pointer/budget test; `perf/etf-default-framing/baseline` freezes
  the matched current source. No forced inlining or representation unsafe.
- **Reopen when:** A segment-preserving producer/consumer design keeps existing
  logical reduction/slice charges and wins a matched quiet-host comparison
  against the current contiguous-buffer handoff.

[Raw comparison](../runs/etf-default-segments-audit-2026-10-14.md) retains all
samples, A/A ranges, inputs and command details. F2 is resolved by the
[accepted contiguous-buffer handoff](../runs/etf-buffer-handoff-2026-10-14.md),
whose comparison ran without concurrent Rust compilation.


## Counted inline cons slots with the current conversion

- **Idea:** Replace the reserved two-child Vec in `OwnedEtfFrame::Cons` with
  `[OwnedEtfValue; 2]` initialized to Nil and a checked fill count. Append into
  one checked slot, refuse a third child, and destructure head/tail at End.
  Group other Vec-frame append arms without the old `values_mut` helper.
  A second variant also replaces root `replace(...).is_none()` with existing-root
  refusal followed by direct assignment. Valid output and iterative retirement
  remain equivalent; both keep frame/value size 128/56 bytes.
- **Verdict:** slower on common non-list and short-list controls. Long lists
  improve, but the broad control cost is not recovered by direct root publication.
- **Evidence:** 2026-10-14, matched current-code default-feature release owning
  ETF test executables. Baseline includes the accepted direct magnitude helper,
  binary buffering and contiguous terminal. Private `conv::perf::owned_conversion`
  builds actual immutable source owners through the canonical process heap,
  checks complete values against independent expected ETF trees before loops,
  and black-boxes complete conversion results. CPU 2, seven alternating A/A
  pairs followed by seven alternating A/B pairs; `instructions:u`, `cycles:u`
  and task CPU time with >=99.5% scheduling and equal digests. Compilation
  finished before measurement; mostly idle host with background VM/services.
  No application-throughput or allocator-census claim is made.
- **Change/source:** `perf/etf-cons-counted/expanded-baseline` is the Vec peer;
  `perf/etf-cons-counted/candidate` is counted slots with original root handling;
  `perf/etf-cons-counted/direct-root` is counted slots with direct root assignment.
  The complete tried source remains in Git history under the historical label
  `experiment/etf-cons-counted`.
  Both kernels are absent from the accepted worktree; no selector or inactive
  production precursor remains. Typed missing/excess-child refusal, complete
  compound values, source retirement and all owning unit/clippy/format checks
  passed; fresh-eyes kernel and harness reviews found no correctness concerns.
- **Reopen:** A shared child-value stack may remove the per-cons allocation
  without spreading inline child storage into the frame dispatch. Compare it
  against the current Vec implementation with these populated controls and
  meaningful refusal/retirement evidence. F6 remains a genuine open finding;
  neither this rejection nor the earlier Option-seat rejection resolves it.

| Candidate / workload | A/A CPU % | A/B instructions % | A/B cycles % | A/B CPU % |
| --- | ---: | ---: | ---: | ---: |
| original-root / bigint-16 | -1.002 | +1.323 | +4.579 | +4.173 |
| original-root / deep-256 | +0.029 | +0.888 | +0.003 | -0.088 |
| original-root / list-1-negative | -0.038 | +3.326 | +4.310 | +4.300 |
| original-root / list-1 | -0.156 | +3.345 | +4.618 | +4.671 |
| original-root / list-16 | -0.916 | +2.682 | +1.032 | +0.332 |
| original-root / list-256-negative | -0.024 | -10.656 | -13.785 | -13.947 |
| original-root / list-256 | +0.049 | -10.548 | -13.357 | -13.366 |
| original-root / list-4096 | -0.256 | -11.102 | -11.995 | -10.130 |
| original-root / listcompound-16 | -0.796 | +1.023 | -0.251 | -0.038 |
| original-root / listheads-16 | +0.458 | +3.397 | +0.310 | +0.532 |
| original-root / small-1 | +0.334 | +3.559 | +5.052 | +5.179 |
| original-root / tuple-64 | +0.026 | +6.457 | +5.676 | +5.170 |
| original-root / tuplemixed-64 | -0.083 | +3.881 | +2.244 | +2.168 |
| direct-root / bigint-16 | +0.783 | +1.049 | +3.421 | +2.966 |
| direct-root / deep-256 | +0.377 | +0.887 | +0.097 | +0.000 |
| direct-root / list-1-negative | +0.000 | +3.156 | +4.564 | +4.912 |
| direct-root / list-1 | -0.273 | +3.173 | +4.581 | +4.630 |
| direct-root / list-16 | +0.289 | +2.662 | +1.057 | +1.114 |
| direct-root / list-256-negative | +0.357 | -10.657 | -13.903 | -13.406 |
| direct-root / list-256 | +0.185 | -10.550 | -13.212 | -13.127 |
| direct-root / list-4096 | +0.022 | -11.102 | -11.922 | -10.050 |
| direct-root / listcompound-16 | +0.114 | +1.005 | -0.287 | -0.380 |
| direct-root / listheads-16 | -0.229 | +3.391 | +0.742 | +0.101 |
| direct-root / small-1 | -0.135 | +2.823 | +5.452 | +5.455 |
| direct-root / tuple-64 | -0.340 | +6.440 | +5.534 | +5.523 |
| direct-root / tuplemixed-64 | -0.291 | +3.879 | +2.131 | +1.871 |

The original-root variant reports small/tuple CPU +5.179%/+5.170%, proper
list1 +4.671%, list256 -13.366%, and mixed tuple/list +2.168%. The direct-root
variant reports +5.455%/+5.523%, list1 +4.630%, list256 -13.127%, and mixed
+1.871%. Root publication was the only delta between those two experimental
sources; every row is compared with the same current Vec peer, not with a
separate modified baseline. Full raw samples, medians/ranges, iterations,
executable hashes, compiler identity and per-leg host CPU snapshots are in the
[raw packet](dreamvm-etf-cons-counted-2026-10-14.json).

The shared pending-cons stack was subsequently accepted against current code;
see [its qualification](../runs/etf-cons-shared-2026-10-14.md). The rejected
inline-seat kernels remain absent from production.

## Retain aligned binary_to_term input instead of staging a copy

- **Idea:** Retain the existing immutable prepared binary source for aligned
  inputs above 64 bytes, keeping bounded staging for unsupported views. The
  direct BIF decision and shared ETF input owner replace no parser or installer.
- **Verdict:** Reject this exact frozen ordinary CLI candidate. Confirmed
  32 KiB and nested-container commands cost +0.436% and +1.579% child CPU;
  paired bootstrap intervals remain above zero. Whole-command RSS ranges
  overlap, and no real-runtime staging-hit fraction is measured.
- **Evidence:** [Dated report and compressed source/raw packet](../runs/retained-etf-decode-input-2026-10-21.md).
  Actual baseline and candidate sources predate the later upstream integration
  and independent encoder completion fix. No broader decode finding is closed.
- **Disposition:** Delete the temporary feature and implementation, retain
  useful real-consumer rig controls. Reopen only with a concrete different
  mechanism and a bounded question against then-current production code.
