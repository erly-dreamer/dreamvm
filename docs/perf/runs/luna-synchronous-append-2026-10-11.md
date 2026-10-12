# Synchronous append experiment: 2026-10-11

This experiment first evaluated a synchronous nil-RHS fast path for proper
left lists up to 31 cells. Boundary measurements exposed a material regression
on the 32-cell fallback case, so the implementation is now narrowed to a
singleton proper left list. The final singleton candidate passes focused
checks and has positive whole-command counters, with a small measured counter
tax on multi-cell fallback. The broader OTP performance goal remains open.

## Scope and behavior

The change stays within the existing selected provider and continuation. It
adds no second append authority, selector, or public API.

- `[] ++ Right` returns the exact RHS without inspecting its shape, including
  when it is not a list.
- The current implementation synchronously returns the exact LHS only for a
  singleton proper list with nil RHS; longer proper nil-RHS lists return it
  through the continuation.
- Multi-cell, improper, or declined projections fall back with original roots.
  Other nonempty appends also use the continuation, which copies left cells,
  preserves the right tail, and raises `badarg` for an improper left spine.

The first implementation used `TermRef::visit_list` with cycle detection and a
31-cell bound below the continuation's 32-cells-per-reduction nil-RHS debit.
Boundary evidence showed that 32-cell fallback still paid both the probe and
continuation walk, causing a material regression. Root's initial bound was a
tradeoff mistake; fresh review had raised the bounded `HashSet` allocation
concern. The current code uses existing `TermRef::with_cons` to recognize one
cons with nil tail. Declined projections preserve continuation roots and debit.
It reuses `NativeCall::return_argument` and adds no owner storage or result
construction.

## Delegation and review

Luna wrote the runtime implementation and fixture tests. Root owned scope,
orchestration, integration, and execution. Supervision caught these issues:

- Scout proposed a 4096-cell probe; root first chose 31 based on the existing
  debit, then narrowed to a singleton after boundary measurements.
- Reviewer missed the existing fixture; root pointed it out before new fixture
  work. Test author proposed 140000 cells; root reduced the case to 8193.
- Root caught a malformed OTP evaluation string; its author corrected it.
- Fresh review missed a `SmallInteger` compile error; the author used the
  canonical integer form.
- Fresh review found no material runtime bug. Integration review corrected
  the function rustdoc and qualified the scope summary for nil RHS.
- Fresh review had flagged the bounded walk's `HashSet` allocation concern.
  Root's initial 31-cell compromise still admitted costly fallback work; the
  singleton redesign removes that walk.

This supports supervised bounded implementation, existing API reuse, and
disjoint code and fixture tasks. Root architecture and scope review, compiler
and test gates, and fresh review remain useful; fresh review alone missed a
compile error. Evidence here says nothing about agent speed or cost.

### Later xhigh handoffs

For the ETS reuse review, the outcome, file ownership, canonical invariants,
and no overlapping Cargo runs were enough for Luna to locate the exact
compiler and matcher APIs. When an initial scout rejects ownership reuse, ask
for evidence covering the complete producer and consumer boundary before
implementation begins. Fresh Luna independently traced ETS result lifetime,
reset and alias handling, and shared-Arc fallback; Sol medium found no
additional custody blocker. Compilation caught a test accessor typo, so review
does not replace compilation. Treat per-operation API limits such as the
current `CallOnly` callback path as implementation boundaries, not BEAM
semantics; check existing native precedent. This supports Luna xhigh owning
bounded safe implementation and review. Keep Sol for risky custody work and
new ABI design. This is a handoff fit observation, not a performance or general
reliability claim.

The writable-copy handoff supplied the current caller profile and requested
one complete construction cut, without prescribing functions to edit. Luna
located the unnecessary full-owner replacement and reused the existing tail
transaction. Fresh Luna and Sol medium agreed on custody. Root review caught
a partial-byte kind expectation and strengthened the retained-root law;
execution then caught a setup assumption that tuple construction always
relocates. Both fixes stayed in the test. This supports delegating discovery
as well as implementation, while checking the proposed behavioral proof and
running it before performance measurement.

The synchronous semantic-pair handoff named the complete operation boundary,
the existing process-owned cursor and root authority, and the requirement to
publish roots before suspension. Luna implemented the stack-root first slice
and promotion without a new traversal or authority. Fresh Luna and Sol medium
review agreed on custody; Sol identified missing work charging on the checked
promotion-failure path and missing mixed compound suspension coverage. The
author repaired both. Running the focused law caught fixture setup mistakes:
visitor arity, process BIF resolution, declared-root mapping and a legitimate
descendant-root request. The corrected law and narrow Clippy check passed,
and fresh Luna accepted the final charge and collection/resume delta.

This supports an outcome-and-invariants brief for bounded safe ownership work,
followed by a fresh review and actual focused execution. Let Luna discover the
existing fixture and service APIs; ask it to handle real returned outcomes
rather than assuming only capacity requests. Keep the Cargo operator separate
from the author. Review agreement does not establish that the test setup is
valid, or that the implementation improves performance.

For the scoped-reader continuation, Luna discovery found that the yielding
ETF path already uses the proposed loan, while direct interpreter root service
still reopens it. Both reviewers caught an outer error-type mismatch. Fresh
Luna then traced the admission counter through a direct native continuation
and found that a fresh local count resets the whole-slot bound. The earlier
Sol custody pass missed that caller relationship. The correction carries the
same count through the existing continuation. Brief reviewers to trace the
complete caller lifetime and budget domain, not just the local borrow. The
focused comparison and collection laws pass after that correction; this is
evidence for supervised Luna review, not proof that either model is sufficient
on its own.

## Evidence

The final singleton candidate passes all three focused nextest tests across
two binaries with no skips. Fixture provenance passes, the three affected
Rust files pass `rustfmt --check`, and the ordinary release-default CLI build
passes. Profiling flags were absent (`RUSTFLAGS` and
`CARGO_ENCODED_RUSTFLAGS` unset). A compiler error was fixed before rerun;
focused compilation and release build were not concurrent.

The regenerated fixture matches live pinned OTP 29.0.5, including this result:
`{not_a_list,1,2,31,32,8193,{error,badarg,{erlang,'++',[[1|tail],[]]}}}`.
The initial 31-cell candidate's existing `scripts/perf-counters.sh`
`callext_bif` workload, with
`CALLEXT_BIF_N=5000000` and `REPEAT=3`, also confirms candidate answers match
OTP. No new benchmark harness was added.

The host was quiet, with no concurrent build. Candidate and baseline campaigns
ran sequentially, not interleaved, so the result does not attribute small
differences to the BIF. The baseline was the frozen ordinary pre-experiment
source. Both direct DREAM counter runs used the same normal-release executable
class, default features, and no profiling flags; each returned the same
expected answer in all three runs.

### Whole-command counters

| Subject | Task clock | Instructions | Cycles |
| --- | ---: | ---: | ---: |
| Frozen ordinary baseline, 3 direct runs | 26.403 s | 256.522 B | 134.468 B |
| First 31-cell candidate, 3 direct runs | 10.296 s | 117.823 B | 52.223 B |
| Final singleton candidate, 3 direct runs | 9.661 s | 112.975 B | 48.900 B |

The direct runs are DREAM-only and include DREAM CLI startup, not OTP boot.
Final task-clock variability was 0.74%; baseline variability was 0.07%.
Against baseline, final task-clock fell 63.4% (2.73x), instructions 56.0%, and
cycles 63.6%. These rows support this workload result but do not isolate the
BIF.

The earlier script net table was a distinct lane: first candidate was
117.409 B instructions and 52.490 B cycles, frozen baseline 255.881 B and
134.171 B. OTP net totals were 0.705 B instructions and 0.174 B cycles; OTP
boot accounts for 51% of its instruction total. Do not mix net and direct
totals or read their cross-VM ratio as isolated BIF performance.

Raw artifacts are under
`/home/devuser/dream-main-disk/tmp/luna-append-experiment-2026-10-11` and are
not committed as JSON.

### Boundary evidence and redesign

The first 31-cell candidate improved the 31-cell case's cycles (0.740 B vs
1.058 B baseline), but at 32 cells it regressed 16.3% in cycles and 29.7% in
instructions. It paid the synchronous probe and then the continuation walk.
Root narrowed the fast path to a singleton. Final singleton boundary results
and same-case baselines, 20,000 iterations and three perf repeats:

| Left cells | Final instructions | Baseline instructions | Final cycles | Baseline cycles | Change |
| ---: | ---: | ---: | ---: | ---: | --- |
| 2 | 1.554 B | 1.526 B | 0.857 B | 0.848 B | +1.8% instructions, +1.1% cycles |
| 31 | 2.215 B | 2.187 B | 1.055 B | 1.058 B | +1.3% instructions, -0.2% cycles |
| 32 | 2.238 B | 2.208 B | 1.070 B | 1.065 B | +1.35% instructions, +0.43% cycles |

The redesign removes the former 32-cell penalty, with a small counter tax on
the measured multi-cell fallback cases. These short whole-command runs include
startup and had variable wall time; use counters for boundary comparison and
do not claim a wall-time result or all-metric nonregression.

### Application comparison

One mixed DREAM/OTP round of the first candidate completed via existing
`scripts/perf-macro.sh`,
`ROUNDS=1`, `SCHEDULERS=1`; rebuilt artifact-set and no-op-manifest checks
passed. Rebuild was 43.394 s DREAM and 0.339 s OTP; no-op was 4.948 s DREAM
and 0.225 s OTP. Historical ordinary-baseline medians were 43.246 s for three
rebuild rounds and 4.807 s for three no-op rounds. There was no apparent
application-level win. One pair cannot establish a small regression; this is
diagnostic evidence for the first candidate, separate from counter repetitions.

The final singleton candidate's one paired round also passed artifact-set and
no-op-manifest checks. Rebuild was 43.090 s DREAM and 0.350 s OTP; no-op was
5.023 s DREAM and 0.227 s OTP. Compared with the same historical three-round
baseline medians, this shows no application improvement. One pair cannot
establish a small regression and remains diagnostic, not a verdict.

## Acceptance boundary

The final singleton candidate passes focused checks and has positive direct
whole-command counter evidence, with a small measured multi-cell fallback tax.
Retain this bounded experiment as a branch candidate and stop the current
microoptimization loop. This does not establish the broader OTP performance
goal or mainline acceptance. No workspace nextest, full gate, or preflight was
run.

The documentation effect is maintainer performance evidence and the provider
contract in the crate scope. Public BEAM semantics and the Rust API are
unchanged.
