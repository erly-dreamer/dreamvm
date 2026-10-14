# Rejected dreamvm-etf performance changes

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
- **Verdict:** slower.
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
  reduction contract violation and broad-tuple regression reject this kernel.
- **Source:** `perf-rejected/dreamvm-etf/preserved-default-chunks` retains the
  full kernel and pointer/budget test; `perf/etf-default-framing/baseline` freezes
  the matched current source. No forced inlining or representation unsafe.
- **Reopen when:** A complete producer/consumer handoff removes one byte copy
  while keeping contiguous output and existing logical reduction/slice charges.
  Prefer a version-prefixed contiguous Vec moved directly into BIF custody.

[Raw comparison](../runs/etf-default-segments-audit-2026-10-14.md) retains all
samples, A/A ranges, inputs and command details. F2 remains open.
