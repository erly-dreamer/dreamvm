# Young construction comparison, 2026-11-12

The common young cursor now serves fitting heap construction, decoded ETF,
binary-split output, ETS result copying and local message copying. The
retired bespoke young-tail builders are removed. Cold ETF control forms retain
the selected continuation rather than a second decoder.

Matched ordinary release comparisons improve the retained codec, parser and
compiler workloads over the post-M7 control. The map instruction regression
found during integration is removed. These results do not establish recovery
against the original pre-C1/C3 product or final release acceptance.

## Method

Both arms use frozen ordinary release binaries, identical input bytecode,
symmetric warmups, interleaved pairs and three samples per arm. A/A controls
measure drift. Both products use the same logical core and a fixed powersave
governor. No competing build, test or measurement runs during timing; an
unrelated persistent BEAM service remains running. This is not host-wide
quiescence.

CPU is whole-child user plus system time from `wait4`. User instruction counts
include the common fixed measurement wrapper; marginal differences cancel
that setup. Every invocation checks complete stdout, including newlines,
against live pinned OTP. The retained ETF and parser fixture bytes match the
control. A separate legacy verification screen also passes, but its historical
single-point ratios are not the paired results below.

## Post-M7 comparison

The larger input from each matched pair gives these whole-command medians.
The candidate also retains the earlier native-wake and fitting-send changes,
so this table compares their combined product with M7. Instruction counts
are in millions; CPU is milliseconds.

| Workload | M7 instructions M | Candidate instructions M | Change | M7 CPU ms | Candidate CPU ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| ETF round trip | 71798.7 | 58444.3 | -18.60% | 3362.5 | 2938.5 |
| Binary parse | 72492.8 | 68682.3 | -5.26% | 3229.3 | 2980.7 |
| Map update | 2533.2 | 2440.3 | -3.67% | 167.8 | 157.1 |
| Compiler | 78856.9 | 73517.1 | -6.77% | 5248.1 | 5049.2 |

CPU ranges separate for the larger codec, parser and compiler samples. Their
larger A/A CPU drift is below 0.9%. Map A/A CPU drift is about 2.6%; its
whole-command improvement includes startup and does not establish a faster
update loop.

The retained map loop constructs a two-pair result from the same one-pair
literal source on each iteration. It already uses the fitting FlatMap path in
M7; it is not a HAMT-update benchmark. A constant post-loop check verifies the
map size and sorted complete pairs, avoiding unrelated map print-order
choices without weakening output checks.

At 100 and 200,000 iterations, startup-subtracted map instructions fall from
8,956.9 to 8,774.9 per update, a 2.03% improvement. Marginal CPU medians are
0.4562 and 0.4566 microseconds per update. Their difference does not establish
a CPU gain. The earlier approximately 12% instruction regression is absent.

## Historical reference and forecast limits

A second direct paired campaign uses the retained historical-source
pre-C1/C3 reconstruction. It is not the unavailable original August executable.
The [preserved reference](pre-c1-c3-baseline-summary.md) retains that provenance
and the original workloads and metrics.

| Marginal work | Candidate / historical instructions | Candidate / historical child CPU |
| --- | ---: | ---: |
| ETF iteration | 4.61x | 4.14x |
| Parser iteration | 1.45x | 1.40x |
| Map update | 3.44x | 4.16x |
| Compiled module | 4.61x | 4.84x |

These are startup-subtracted comparisons on the retained inputs, not a new
full-basket recovery claim. The performance gap remains substantial.

Removing decode staging alone does not meet the proposed whole-round-trip
codec target. The [earlier phase screen](young-cursor-etf-screen-2026-11-11.md)
records an encoder cost that alone exceeds that whole-command forecast;
this run does not requalify those phase totals. Parser match evaluation and
encoding/equality retain their separate consumers. The map forecast also
cannot be attributed to removing HAMT yields from this already fitting
FlatMap loop. Broader instruction execution and map/collection costs remain
owned by the existing performance plan.

## What the review changed

Existing map child values remain qualified even when their keys tuple shape
is already proven. Value slices qualify together; arbitrary fill callbacks
retain their check before the next callback. Canonical immediate prefixes
avoid opening geometry while malformed words and references retain the
original qualifier.

Cursor construction keeps private finalization inside the segment callback,
after heap policy admission. Explicit cursor users retain consuming commit.
This lifecycle change is effectively neutral in matched instruction controls;
it does not justify a large copy-cost claim.

Packed metadata fills keep their boundary-nibble checks. Explicit short stores
need targeted inlining: the ordinary-inline match and a smaller empty-span
guard both regress the retained controls because normal inlining is lost.
Those source shapes are removed. The retained explicitly inlined form gives a
small measured win, below the proposed instruction saving.

Decoded events borrow canonical atoms and identities from their reader.
Moving only identity fields aside would not make the old event Copy, because
it also owns an AtomIndex. The borrowed carrier preserves destination domain
checks and retained identity ownership. Its independent codec comparison
reduces ETF500 instructions by 0.87%; map instructions remain neutral.

## Replay and validation

Build with `cargo build --release -p dreamvm-cli --bin dreamvm`, freeze both
arms and follow the [quiet measurement procedure](../quiet-host-measurement.md).
Use `scripts/perf-fixed-compare.py` with `--task-cpu wait4-total`, complete
expected stdout, A/A controls and the same core for both products.

The codec uses `subsys_etf:run/1` at 10 and 500 iterations. The parser uses
`subsys_binparse:run/2` with 1,048,576 bytes and 20 or 200 iterations. The map
entry is `map_update_cost_control:run/1`, wrapping the unchanged
`op_cost_probe:run(map_put, N)` at 100 and 200,000 iterations with the complete
result check above. The compiler entry is
`blindspot_probe:run(compile_forms, N, 30)` for 2 and 22 modules, checking both
its printed byte count and return value. These map and compiler screens use
separately retained session probe modules; replay requires those bytecode
inputs alongside the comparison binaries. Retain their source definitions
and compilation settings when preparing a new probe. Load fixtures in pinned
OTP with `-pz` and retain the exact newline. Keep captures outside the
repository.

Focused cursor, selected decoder, malformed-child, ownership and encode-fence
controls pass, with independent reviews of the changed boundaries. All 17
integrated gate steps pass. Workspace nextest passes 11,084 tests, with 166
existing skips. Full release preflight remains reserved for the integrated
multi-stage acceptance boundary.
