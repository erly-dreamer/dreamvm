# 0056: Execute complete borrowed native loop regions

Status: Rejected under a since-removed 20 percent rule; implementation deleted; open for re-evaluation
Date: 2026-10-12

## Rejection

The candidate passed its focused real-loop result, effect and retirement law.
Across three paired runs, the median whole-command task-clock reduction was
14.84 percent at +S1 and 23.28 percent at +S4. It was rejected because this
ADR required at least 20 percent on both target rows. That fixed threshold no
longer applies (`docs/stewardship/performance.md`): a gain of this size is
judged against the cost of the code that produces it, so the rejection is open
for re-evaluation. The run stopped before the
append and regression-control rows; it does not qualify promotion. The
source and direct feature have been deleted.

The historical screen used Rust 1.95.0, OTP 29.0.5, ordinary default-feature
release executables, and the candidate's direct `borrowed-loop-jit` feature.
The saved baseline's erly source was not captured, so the comparison does not
isolate the implementation change. Three paired runs of
`subsys_counters:run(4, 3000000)` returned the exact OTP answer
`{4,3000000,12000000}` at each scheduler count. Whole-command task-clock
includes startup; no boot subtraction applies to this table.

| Schedulers | Baseline median ms | Candidate median ms | Paired change | Paired range |
| --- | ---: | ---: | ---: | --- |
| 1 | 17493.86 | 14898.46 | -14.84% | -16.04% to -14.58% |
| 4 | 21566.78 | 16577.53 | -23.28% | -23.37% to -21.91% |

One bounded profile had unresolved callers and did not attribute remaining
cost to a specific path. No append or regression-control rows were run. These
limits require a fresh complete-consumer comparison before re-evaluation;
the intermediate gain establishes no pre-C1/C3 recovery.

## Context

The ABI 3.3 mixed loop candidate was deleted after its complete counter row
regressed. It still crossed the canonical operation callback for scalar
decrement, frame changes, moves and the tail edge. That result does not test
the larger boundary considered here. The existing real append and counter
fixtures contain a repeated shape of Small control, compound values in the
original X/Y registers, one canonical CallExt effect and a same-function
backedge.

## Decision

Select a new, source-derived native product only if one invocation of the
original Dispatcher loan can carry the complete admitted loop. Generated
code executes proven Small arithmetic, frame/control transitions and the
same-entry backedge without a per-source runtime callback. It crosses to the
canonical Dispatcher for each effect-capable CallExt and for exceptional
materialization or exit. The plan derives from validated instructions and
statepoints, never a module, function or fixture name. Use ABI 3.4, artifact
discriminator 7, and definition roles 18 (entry), 19 (body), and 20 (CallExt
boundary). Rejected product identities remain rejected. The actual producer
and loader bind layout and source commitments to these roles.

Keep the product behind the direct, default-off owning JIT feature
`borrowed-loop-jit`, with no facade forwarding. This feature must not activate
the older ABI 3.0 experiment: the complete-loop counterfactual changes this
product alone. Reuse the existing safe closed-object loader and one private
audited invocation boundary. Bind actual context layouts and offsets, the
source plan, product and roles into the artifact commitment. The separate
diagnostic schema remains unchanged; these roles are not silently added to it.

The original X/Y register inventory and Dispatcher remain the only term and
execution authorities. The generated ABI carries opaque contexts, typed
Small values, source/debit/step receipts and frame coordinates. It carries no
term word, register pointer, retained lexical view or alternate root bank.
Before CallExt or any exit, the invocation materializes the exact canonical
registers, frame, GC-live state, source IP and paid phase. A completed effect
may continue only after the same owner and exact planned successor are
validated. Pending, yield, epoch change, trace/intercept, terminal result or
owner change ends generated execution; completed effects are never retried.

Admit a closed source grammar with proven initialization, X/Y aliases, one or
two frame slots, and one exact same-function tail edge. Checked Small
arithmetic exits before its source on non-Small input or overflow. In
particular, a counter effect before bad arithmetic remains completed once.

Every original source keeps its debit, poll and slot-step accounting. Seed
the count from the original request, count zero-cost sources, and publish the
count and paid phase to the borrowed Dispatcher on every handoff. Preserve
latency and signal handling, budget and step limits, young-allocation
pressure, and Acquire observations of code epoch and selected trace-pattern
generation before eliding a CallOnly boundary. Debugger, breakpoint,
code-query and local-BIF intercept paths must remain observable at that
boundary. A source shape is admissible only when these checks and the
original pre-effect refusal behavior are preserved at the same source.

Capture trace-pattern generation consistently with the original tail
preflight and preserve dead-X clearing. The self-GC, system-task and signal
one-shot flags are protected by the exclusive, non-Send resident loan. A pure
interval cannot arm them; each canonical effect must run the original postlude
before returning Completed. This permits eliding pure-source postludes,
without eliding external signal handling or an effect-capable postlude.

Allocate remains ordered after its taken guard. At that source, preserve the
original live-count update, capacity/refusal decision, Nil initialization
and frame watermark. Generated logical frame transitions may replace
canonical frame callbacks only when the source plan proves equivalent
scrubbing, root visibility, capacity behavior and exact materialization at
every CallExt and exit. If those facts cannot be proved for a source shape,
decline that shape before effects.

A reusable reservation requires a qualified no-allocation interval or fresh
exact capacity facts after an effect. Never move its check before the zero
guard or infer allocation behavior from a fixture or BIF name. Refusal retains
the original source, live count and paid phase before opening the frame.

## Qualification and stop condition

Use the existing `callext_bif_loop` and `subsys_counters` BEAM fixtures and
pinned OTP oracles. The first runtime law must show actual generated loop
activity, an exact completed backedge, live compound roots across the
canonical effect, correct frame transitions, and once-only yield or handoff.
Then compare the complete maintained append and counter rows against the
ordinary default and retained pre-arc reference on the same host. Require
a paired CPU improvement over the ordinary default on the target rows that
pays for the added code, report both pre-arc and pinned-OTP standing, and check affected
compiler and message rows for regression. Stop and delete the candidate at
the first failed semantic law or a slower result. These local checks do not replace
the broader recovery goal's per-metric reference ceilings and final acceptance.

## Consequences

This contract records the bounded complete-loop design that was evaluated.
It extended neither ABI 3.0 nor ABI 3.3. The candidate failed the required
CPU gate and supplies no production authority or recovery claim. Its source
deletion is complete. The immutable BIF reader loan remains a separate scoped
behavior; its participation in a failed combined screen does not establish a
standalone whole-row result.
