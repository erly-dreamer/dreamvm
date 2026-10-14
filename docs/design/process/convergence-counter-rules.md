# Runtime counters and conservation

Status: Current observation guidance for
[interop](../../plans/rust-beam-process-convergence.md) and
[performance recovery](../../plans/otp-performance-gap-closure.md).
These rules concern diagnostic evidence, not BEAM reductions or authoritative
resource accounting.

## Count a defined event

A counter counts an event such as admission, publication, retry, completed
work, or retirement. A gauge reports currently retained resources. Give it a
clear increment/decrement boundary at the owning code. Keep semantic effects
separate from attempts, refusals, physical copies, and service retries.

Counters may vary with scheduler count, contention, collection, batching, and
interleaving. That variation can expose the performance problem. Only a
source-defined semantic count is expected to stay fixed for fixed logical work;
physical work and retries are not load-independent by definition.

Define meaning where the counter lives. No central registry, new receipt
hierarchy, or complete counter framework is required before a bounded probe.
Temporary instrumentation is suitable when the question has no ongoing consumer.

## Match scope and measurement

Record workload, executable, instrumentation, scheduler topology, start point,
and snapshot boundary with a claim. A count has no intrinsic rate or percentage;
its denominator and elapsed interval come from the measurement.

Current counters ordinarily start with their VM. Use a fresh VM for an
independent campaign baseline, or a declared before/after interval when that is
the question. Do not reset counters while related work is in flight and then
claim lifetime conservation. Reads do not mutate counts.

An instrumented executable explains mechanisms. Its time is not ordinary-build
time. Compare equal instrumentation when judging count differences and measure
the retained runtime separately.

## Conservation

A conservation equation names a complete tracked population and compatible
owners, units, scope, and snapshot. For example, begun operations are partitioned
into refused, completed, and still-live operations only if those categories are
exclusive and cover every terminal. Count transfers at their real owner change.

Use quiescence or an exact synchronized snapshot for a final equation. The
tracked operations need to settle; an unrelated daemon or idle service need not
exit. A mid-flight snapshot is useful diagnosis if its pending work is reported.
Do not combine unrelated timestamps and call the residual a leak.

Per-process, per-scheduler, or VM totals are valid for their declared scopes.
Sum disjoint contributors exactly when the equation spans owners. Cross-stage
relations need actual correspondence, such as tracked message identity; equal
aggregate numbers alone do not prove that the same operations were conserved.

Saturating counters report saturation and cease to support exact equations.
Aggregate overflow is also explicit. A partial or saturated result is
inconclusive for its dependent claim, even if other rows pass.

## Cost and use

Keep diagnostic counters behind the owning crate's observation configuration,
a test configuration, or a temporary probe. Disabled instrumentation should add
no common-path work. Required semantic/resource accounting keeps its own law.
Do not add global atomics to every process operation solely to fill a report.

A small useful set can distinguish attempted admission, actual invocation,
useful native work, fallback, effects, suspension, and terminal outcome. Add only
what answers the current uncertainty. A successful-definition dump does not
measure workload-wide coverage.

Counts complement real behavior and performance controls. Zero helper
admissions does not prove same-pid semantics. More native entries does not prove
less CPU. Flat instructions does not exclude reduced contention. Interpretation
follows the [performance plan](../../plans/otp-performance-gap-closure.md).
