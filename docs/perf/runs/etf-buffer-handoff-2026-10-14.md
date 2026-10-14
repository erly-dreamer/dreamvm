# ETF contiguous-buffer handoff

Source labels in this record are historical lookup keys. The local experiment
branches and tags were removed after consolidation. The [frozen source
inventory](../experiments/audrey-source-snapshots-2026-10-14.json) maps them to
exact revisions retained in the history of `audrey-improvements-20261013`.

Status: Accepted for ordinary nonlocal, uncompressed output

The lower stream now writes the version byte before its bounded body flatten
and hands the resulting Vec directly to the BIF. It removes the complete
intermediate consumer allocation/copy and terminal chunk-table/boxing work.
The lower stage still charges the same body bytes. The BIF still measures two
logical version/body segments and accounts the same 4096-byte consumer slices
before reaching the existing terminal. Deferred MagicRef publication and final
Binary-category result allocation retain their existing order and retry custody.
Local hashing and compression keep their existing framed chunk path.

The [earlier segment-preserving candidate](etf-default-segments-audit-2026-10-14.md)
was removed because fragmentation changed consumer yields/reductions and slowed
broad tuples. This handoff keeps contiguous output and preserves those phases.

Both source sets use default-feature release ETF test executables and the same
private `selected_encode::perf::terminal_sink` workload. The baseline keeps the
old copy with the common consuming terminal API; only the candidate emits the
buffer. CPU 2, seven alternating A/A pairs followed by seven alternating A/B
pairs per workload, instructions:u/cycles:u/task-clock:u, matching work digests,
counter units and >=99.5% scheduling are controlled by the frozen runner.
Source and generic-codec verification happen before loops, and full output is
black-boxed and retired. The owning driver isolates real lower encoding plus
bounded consumer copy/accounting; it does not claim application throughput or
measure scheduler dispatch. Real runtime tests cover the complete consumer.

The measurement window was mostly idle. Whole-comparison process snapshots show
no concurrent Rust build/workflow tests, and CPU counters bracket every leg.
Short-run variation remains visible in A/A ranges rather than being rounded
away. Later builds/tests occurred after this window and are not pooled into it.

| Workload | A/A CPU % | A/B instructions % | A/B cycles % | A/B CPU % |
| --- | ---: | ---: | ---: | ---: |
| binary-1048576-rss | +0.412 | -0.069 | -13.589 | -14.841 |
| binary-1048576 | -0.073 | -0.097 | -19.173 | -20.759 |
| binary-8 | -0.839 | -16.152 | -4.186 | -3.941 |
| compressed-4096 | -0.461 | +0.003 | -0.386 | -0.572 |
| iovec-4096 | +1.040 | -0.901 | -0.993 | -0.345 |
| local-4096 | -0.789 | +0.011 | +0.034 | +0.598 |
| small-1 | +0.171 | -24.648 | -11.766 | -11.272 |
| tuple-4096-rss | -0.094 | -0.406 | +0.149 | +0.188 |
| tuple-4096 | -0.190 | -0.441 | +0.073 | +0.227 |

The scalar and 1 MiB binary cases improve. Broad tuple cycle/CPU medians are
+0.073%/+0.227%, with overlapping CPU ranges 52.56–53.52 and 52.69–53.18 ms.
Local/compressed controls have essentially unchanged instructions and overlapping
CPU ranges; iovec output also improves slightly. No fixed percentage threshold
is used: removal of a redundant copy and clearer buffer custody justify keeping
the change where performance is comparable.

The moved buffer retains serializer growth capacity. Reported baseline/candidate
capacity: scalar3/8 bytes; binary8:14/16; binary1MiB:1,048,582/1,048,592;
tuple4096:8,198/16,384; local4107/4107; compressed325/325; iovec4102/4102.
The result Binary allocation remains exact; these capacities describe the
intermediate buffer retained across logical accounting/yields. Seven-pair
process peak RSS medians are 11,848/11,424 KiB (-3.579%) for the 1 MiB workload
and 11,424/11,424 KiB for broad tuples. The same Python wait4 wrapper is used on
both sides. RSS includes source/reference buffers and possible pre-exec inherited
memory; wrapped CPU rows include wrapper work. Use unwrapped rows for codec CPU
claims. This is a measured transient capacity trade, not a packing/growth policy.

Validation: 43 ETF tests and affected-crate clippy pass. The ownership test takes
an exact-budget Pending after the body copy, then verifies Ready0 transfers the
same Vec pointer and capacity. Eight real-BEAM pinned-OTP scheduler tests pass
with test-observability, covering the complete ETF family, options/errors,
MagicRef transfer/expiry, cross-owner identity, interleaving and major GC. The
CLI local/iovec differential passes, including unchanged roundtrip/hash behavior
and backing-size semantics. Fresh-eyes review found no blocking concern across
producer, consumer, accounting, refusal custody and publication.

Source tags `perf/etf-buffer-handoff/capacity-baseline` and `candidate` freeze
both builds, and `perf/fixed-compare/wait4-rss` freezes the runner. The baseline's
unselected ownership proof intentionally expects the candidate; the measured
driver checks correct output on both sides. The [raw packet](etf-buffer-handoff-2026-10-14.json)
retains compiler/lock identity, every sample, exact iteration count, invocation,
binary digest, capacities and host evidence. Replay the frozen executables with
`scripts/perf-fixed-compare.py --baseline <baseline> --candidate <candidate>
--cpu 2 --output <packet> --env DREAM_ETF_SINK_CASE=<case>
--env DREAM_ETF_PERF_ITERS=<iterations> -- --ignored --exact
selected_encode::perf::terminal_sink --nocapture`; RSS adds `--peak-rss`.

Documentation effect: internal consuming handoff and implementation performance
change. Hidden rustdoc and both owning scope documents describe current custody;
public BEAM behavior and the user learning path are unchanged. F2 is resolved.
