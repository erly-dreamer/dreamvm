# ETF bounded binary payload buffering

Source labels in this record are historical lookup keys. The local experiment
branches and tags were removed after consolidation. The [frozen source
inventory](../experiments/audrey-source-snapshots-2026-10-14.json) maps them to
exact revisions retained in the history of `audrey-improvements-20261013`.

Status: Accepted after [current-terminal qualification](etf-binary-current-2026-10-14.md)

The resident binary writer previously allocated and retained one wire buffer per
at-most-eight-byte event. The candidate keeps one copied payload buffer in the
scalar continuation, reserves no more than its declared byte width or remaining
wire budget, admits every event before mutation, and publishes the payload when
all declared bits have arrived. Counting mode reserves no bytes. Cursor movement,
physical wire count, bounded work charges and deferred MagicRef effects retain
their existing contracts. Shared retained binary backing follows its existing path.

Both source sets use default-feature release ETF test executables, the same private
fixed-work drivers and CPU 2. Seven alternating A/A pairs precede seven alternating
A/B pairs per row; all hardware counters must run >=99.5% of their interval.
`instructions:u`, `cycles:u`, and `task-clock:u` medians follow. Setup and independent
generic-codec assertions precede each loop; complete results are black-boxed and
retired. Resident workloads feed real bounded semantic events into
`SelectedEtfEncodeStream`, including full finalization. They isolate the writer,
rather than claiming interpreter/BIF/application throughput. The retained control
uses actual shared immutable backing and the preencoded body admission boundary.

The first window was mostly idle with no Rust/workflow build load; it showed
1 KiB/1 MiB instruction reductions of 67.047%/69.342%. Expanded controls and final
runs encountered resumed builds/workflow tests. Their CPU timings remain
loaded-host smoke, despite repeatable instruction reductions. Source and harness
changes are separated in the packet, never pooled into one median. Final rows
capture host CPU counters around every leg and environment/process evidence
around each whole comparison.

| Final workload | A/A CPU % | A/B instructions % | A/B cycles % | A/B CPU % |
| --- | ---: | ---: | ---: | ---: |
| binary-1024 | -0.259 | -67.154 | -72.528 | -70.087 |
| binary-1048576-rss | -0.141 | -64.876 | -61.690 | -59.103 |
| binary-1048576 | -2.741 | -69.454 | -70.665 | -67.613 |
| binary-8 | +0.280 | +1.669 | -3.144 | -3.274 |
| compressed-4096 | +0.492 | -38.609 | -49.732 | -49.179 |
| empty-0 | +0.030 | +3.126 | -3.454 | -3.147 |
| iovec-4096 | +0.155 | -68.563 | -75.469 | -73.505 |
| local-4096 | -0.308 | -59.333 | -65.139 | -63.629 |
| partial-4096 | -0.222 | -68.179 | -75.296 | -73.299 |
| retained-1048576 | -1.271 | +0.007 | +0.376 | +2.002 |
| size-1048576 | -0.086 | -15.542 | -7.957 | -8.408 |

Process maximum RSS uses the same Python `wait4` wrapper on both sides. For ten
1 MiB encodes, seven-pair A/A medians were 20,056/19,944 KiB (-0.558%); A/B
medians were 20,036/11,612 KiB (-42.044%). This measures the complete child-process
high-water mark, including possible pre-exec inherited memory, reference buffers
and source data. It is not an exact payload allocation count. Wrapped CPU rows
include Python-wrapper work; use the separate unwrapped rows for writer CPU claims.

The scalar continuation grows from 40 to 48 bytes and the visitor from 120 to
128 bytes. Retained-control instruction work is nearly unchanged (+0.011%);
its small loaded-host timing differences are not an acceptance result. Empty
and short binary controls also require quiet qualification. The initial scalar
controls had lower cycle/CPU medians with modest instruction increases; raw
samples retain those limitations rather than hiding the controls.

Normal tests independently check exact generic ETF bytes and counted widths for
empty, byte-boundary and partial-bit values. Additional tests reject crossing
wire and declared-bit budgets before advancing the cursor/count, cap allocation
for a u32-max declaration under a five-byte wire budget, and verify a captured
binary's enclosing local-fun size through the generic decoder. Mode controls
validate iovec copied/scattered geometry and ordinals, local hash/body, compression
roundtrip, real retained backing and exact empty length. All 42 normal ETF tests
and clippy pass; four explicit performance drivers remain ignored in ordinary runs.
Fresh-eyes reviews found no blocking concerns in kernel, controls or RSS wrapper.

The [raw packet](etf-binary-buffer-audit-2026-10-14.json) contains build class,
compiler identity, source tags, every sample, command, iteration count and digest.
Final source tags are `perf/etf-binary-segments/final-baseline` and `final-candidate`;
the measurement runner is frozen under `perf/fixed-compare/wait4-rss`. All prior
boundaries remain identified in the packet. Reproduce with
`scripts/perf-fixed-compare.py --baseline <binary> --candidate <binary> --cpu 2
--output <packet> --env DREAM_ETF_BINARY_CASE=<case> --env DREAM_ETF_PERF_ITERS=<n>
-- --ignored --exact selected_encode::perf::binary_encoding --nocapture`;
mode controls use `binary_modes`, and RSS adds `--peak-rss`.

Documentation effect: implementation-only allocation change and maintainer
measurement evidence; no public behavior/API change. F8 is closed by the current-terminal qualification; no backlog entry was created.
