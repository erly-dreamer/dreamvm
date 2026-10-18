# Real BEAM Bif0 dispatch

This private Linux consumer drives compiled `self/0` and `node/0` loops through
ordinary Sched/Interp libraries. Enable `dreamvm-sched/bif0-dispatch-bench` and
build `--release --bench bif0_dispatch`. The current interpreter consumes
lowered static-BIF and process-BIF indices when present and validates process
indices before dispatch. Hint-stripped rows exercise the existing name-lookup
fallback. This benchmark no longer selects between dispatch implementations.
Observer-enabled or test-library compositions are rejected.

Inputs are fixed in `docs/perf/experiments/bif0-dispatch-hints-inputs-2026-10-16.json`.
Set `DREAM_BIF0_CASE`, `DREAM_BIF0_TOTAL`, `DREAM_BIF0_POPULATION`,
`DREAM_BIF0_STRIP_HINTS` (`true`/`false`) and comma-separated `DREAM_BIF0_CPUS`.
There are twelve rows: self, node, alternating and no-Bif0 controls on one/four
homes, one-home retained-4096 controls, and one-home cached-hint-stripped controls.
Each full row has 262144 aggregate calls (or control rounds). Alternating performs
131072 aggregate two-call rounds. Reduced semantics use total4, except the
four-home alternating row uses total8 so every home performs one complete round.
The consumer enforces divisibility by owners, and by twice owners for alternating.

Before activation, the real lowered loop bodies must contain precisely self,
node, self+node, or no Bif0 respectively, with actual static/process resolver
metadata. Hint-stripped rows clear only that metadata in the same compiled module.
Missing/optimized-away opcodes fail qualification. The fixture receives each
original runtime PID and the original VM wire node as its independent oracle;
every target call must match. No-Bif0 means no Bif0 in its loop; arithmetic may
use other BIF instructions.

One or four pinned 16MiB threads own real same-VM SchedulerSet homes, whose shared
identity, environment, directory and LiveSet are checked before publication.
Tasks first reach their actual empty-mailbox Waiting state. Only then does the
controller publish Go and original identities through the canonical envelope
route. The 4096-cell graph is built once as the original entry argument, retained
by the outer BEAM frame throughout every call, and compared in full on return.
Every owner checks its normal original-PID exit and complete result. All homes
continue servicing until global physical Store (including Closing), kernel and
LiveSet absence and empty pending owner-exit, resident-service and resident-action
queues are proven under the same teardown deadline. Only actual Drained uses the existing 1ms park adapter;
service steps, other results and parks are variable and reported.

Shared absolute Prep, Work and Teardown phases each allow 600 seconds. All normal
full results must arrive before one shared BeginTeardown deadline is distributed.
Use the same external `timeout --kill-after=10s 2100s` bound for every invocation.
Whole-command measurements include loading, lowering/hint checks, setup, threads,
control publication, complete validation and teardown. Four homes share a VM;
this is neither an isolated lookup measurement nor an application/scaling claim.

The fixture source, generated BEAM bytes, and provenance entry are present in
the workspace. Its pinned OTP 29.0.5 differential and focused semantic controls
are qualified. The accepted bounded A/B result selected the current lowered-
index dispatch; its measurements and limits are in the selection commit. This
file documents the retained fixed-work consumer for future current-code runs.
