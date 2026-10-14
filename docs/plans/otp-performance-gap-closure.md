# Performance recovery and OTP gap closure

This plan owns measurements and retention decisions for the
[joint runtime delivery](runtime-architecture-ceiling-removal.md).
Rust interop and performance are equal shipping requirements. The
[performance status](../perf/status.md) owns current numerical claims;
[dated runs](../perf/runs/) own provenance. The
[C1/C3 lessons](../perf/c1-c3-recovery-lessons.md) explain the structural
questions which now guide the work.

## Acceptance target

Recover every original pre-C1/C3 metric using its retained workload, input,
features, and configuration. Compare against the reconstructed historical
DREAM product and separately against pinned OTP. For a previously faster DREAM
row, choosing slower OTP as the ceiling does not establish recovery.

The standing direction remains representative OTP parity or better. Known OTP
gaps remain visible after historical recovery. No averaging, aggregate class,
boot subtraction from a different command, or smaller diagnostic input can
close a failed original row. A mixed-language feature also needs its own
measured complete-operation cost.

Correct results, error shapes, ordering, reductions, progress, and code lifetime
are required. A faster incompatible result is rejected. A small improvement
can be useful; no arbitrary percentage replaces the judgment about value and
complexity.

## Maintained workload obligations

Keep the original CPU, subsystem, message, application, compiler, startup,
memory, socket/TLS, compression, timer, distribution, and scheduler-scaling
rows from the [historical baseline](../perf/runs/v0.8-full-baseline-2026-08-02.md)
and subsequent qualified pre-cut records. Restore full authored inputs after
bounded diagnostics. Retain default and interpreter historical controls where
they distinguish missing native execution from ordinary runtime cost.

Add the same-pid interop consumer: first and warm calls, payload conversion,
queued receive, cancellation, idle wake, nested calls, and mixed-load latency.
Track both useful work and resource cost. This adds a product requirement; it
does not replace the historical basket.

## Prioritize complete causes

Current evidence identifies these work areas, without assigning an invented
universal ranking or speedup:

- common call, helper, ABI-entry, and continuation work;
- construction misses which rebuild existing owner storage;
- minor collection which recopies old storage;
- message and alias publication, root folding, and native receive ownership;
- binary traversal and semantic comparison; and
- shared ownership contention and scheduler/cross-home synchronization.

Choose the next change from a current profile or a bounded mechanism probe.
GC cannot explain a message workload with little measured collection cost.
Map algorithms cannot explain map-free ETF. A high self share in an inlined
loan symbol is not proof of expensive loan acquisition.

Interpretation of component tournaments stays within what they measured.
Broader native coverage matters only when admitted useful work increases and
helper, publication, compilation, or memory work does not absorb the gain.

## Lean measurement loop

1. Name one complete operation, the attributed cost, and the candidate's
   expected effect. Read the actual producer and consumer first.
2. Freeze the candidate and command identity. Use existing scripts and fixtures,
   with ordinary release timing separate from diagnostic builds.
3. Check original output and a focused semantic control. Measure the affected
   original row and the few controls whose shared boundary changed.
4. Keep justified wins and disclose tradeoffs. Delete rejected source while
   retaining the compact result and reopen condition.
5. Refresh the whole basket after a meaningful retained batch and at integrated
   acceptance, rather than after every attribute or reversible spike.

Use serialized, pinned, interleaved quiet-host runs for small timing decisions.
Instructions help identify executed work; contention can improve with flat
instruction counts. Separate whole-command CPU, wall time, in-VM time, latency,
and throughput. Record scheduler settings, startup share, toolchain, executable,
feature, source, and input identity alongside the result.

Temporary census and profile instrumentation should answer one question and
leave the ordinary runtime. Do not require a permanent observer framework or
a full suite before testing a simple hypothesis. Safety and semantic checks
expand with the actual risk when a prototype becomes an integrated candidate.

[Counter guidance](../design/process/convergence-counter-rules.md) separates
semantic effects, physical work, live gauges, and exact conservation claims.
It does not require load-invariant retry counts or a central observer framework.

## Remaining attribution work

Keep these unresolved capabilities available when the next question needs them:

- Join executed native ranges to exact definition, producer, BEAM offset, and
  code lifetime, accounting for reload and reused addresses. Report lost and
  unattributed samples; do not charge ambiguous shared-helper samples to one
  call site.
- Measure workload-wide attempts, typed refusals, interpreted coverage,
  completions, deopts, yields, and resumes. A successful-definition dump or one
  exact-site observer is not the denominator for useful native coverage.
- Distinguish available semantic/type facts, consumed facts, guards, and actual
  runtime representations when deciding whether specialization can remove work.
- Use sieve and real message/application controls to check uninterrupted native
  duration and sibling latency across admitted engines.

Reuse existing capture and counters. Temporary instrumentation can answer a
bounded question; a permanent observer or new report schema needs an ongoing
consumer. These capabilities are not prerequisites for an obvious local fix.

## Retention decisions

Prefer deleting unnecessary work and reusing existing owners over new caches,
proof receipts, special result paths, or another private ABI. Keep a small gain
which costs little readability. A complex optimization needs measured value
which pays for its maintenance, footprint, and cross-workload effects.

An ownership prerequisite with a concrete next consumer can be accepted as
an enabler; do not label it a speedup. Reopen physical design when repeated
local fixes leave a coupled cost, not simply because an old decision exists.
A replacement preserves the agreed semantics and closes its actual safety and
resource boundary.

## Release evidence

At the integrated runtime candidate:

- every original row completes on its retained input with recorded historical
  and pinned-OTP comparators;
- every required historical metric is recovered within justified measurement
  uncertainty, with no unexplained failed row hidden by another metric;
- supported native homes pass and have measured same-pid interop costs;
- useful scaling, online-scheduler semantics, fairness, and tail behavior hold;
- native-only density, peak/simultaneous space, backlog, shrink, attribution,
  and final-owner reclamation are qualified; and
- exact outputs, focused controls, integrated correctness and required safety
  and release checks pass.

Unmeasured rows remain open. Prototype output agreement does not establish
complete native mechanism or lifecycle qualification. The release record names
any remaining OTP gap without confusing it with recovery from DREAM's own
previous baseline.
