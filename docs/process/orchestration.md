# Parallel work and integration

Parallel work is useful when the tasks are independent. Use the session's
available tools and permissions; this page does not require delegation, a
particular model, or repeated review passes.

## Invariants

One maintainer owns integration and final design decisions. Workers know
whether they share files or have isolated worktrees. Divide edits by ownership
boundary and preserve another author's changes, index, and branch history.
Inspect current status before reporting or integrating work.

Parallel builds use separate on-disk Cargo targets under the setup in
[AGENTS.md](../../AGENTS.md). Never use RAM-backed /tmp for a workspace target.
Use scripts/agent-pool-reset.sh for pool cache seeding and interrupted reset
recovery; a manually copied warm target can retain path-sensitive artifacts.

In a shared checkout, the integrator owns the Git index and commits. A
worktree-only restore uses git restore with its source and worktree options;
checking out a historical path can stage it as well. Neither operation is a
routine substitute for recoverable checkpoint commits.

## Dispatch a coherent outcome

A short brief names the outcome, editable boundary or read-only scope, relevant
contract, and the evidence needed. Give the worker room to derive the local
implementation. Add constraints for a concrete risk, not every conceivable
failure. Include the first-read alignment rules from
[AGENTS.md](../../AGENTS.md), including rereading after compaction. The
integrator resolves conflicting architecture judgments.

Assign substantial, coherent parts of the highest-priority work, including
design or blocker removal when that is what progress needs. Let workers carry
their batch through its real consumers and validate it together; do not create
a separate review and validation cycle for every small patch. Keep agents
occupied with useful independent work, not easier findings chosen to avoid a
large effort. Do not open more implementation while ready work is accumulating
in an integration or measurement queue.

Do not split one changing ownership interface between independent writers.
A read-only review can run beside implementation. A coding task can proceed
independently when its files and dependency contracts are stable.

Shared-checkout builds require stable tested source, including affected
dependencies. Coordinate a short source hold and one cache operator when
necessary; release unrelated writers as soon as the build ends. Isolated
worktrees can build independently under the integrator's resource coordination.
Comparative timing is serialized on a quiet host; the integrator obtains pause
acknowledgements and checks actual processes before measuring. Documentation
checks may use a suitable existing xtask executable without
rebuilding changing runtime dependencies.

## Review the changed boundary

Trace the actual producer into its consumer. Check every outcome, including
refusal, retry, partial progress, cancellation, and close. Preserve error origin,
paid work, exact generations, and final ownership. Successful compilation or a
source review does not establish exercised runtime behavior.

Use real fixtures and production bootstrap for runtime claims. Verify that the
admitted input executes the intended useful native work rather than only binding
an artifact or entering a generated wrapper. For a perf hypothesis, measure
that consumer early. Add missing regression coverage and deeper review when the
candidate proves useful and the changed boundary warrants them.

A fresh reviewer gets the intended outcome and diff, with the genuine open
questions. Do not supply a narrative that tells the reviewer which conclusion
to reach. Review depth follows concurrency, unsafe, API, or ownership risk;
model calibration history does not become a permanent workflow.

## Supervise without ceremony

When progress appears stale, inspect worker state and the current diff. Resume
a clear task with a short continuation; avoid rewriting its brief and causing
duplicate work. Use the available tool that actually resumes a stopped worker.
Route concrete unresolved findings through the [working loop](loop.md).

A historical commit range does not show uncommitted work. Workload answers come
from the fixture or oracle, not a guess from its numeric arguments.

## Integrate

Inspect the combined diff and resolve ownership/API questions before mechanical
conflicts. Save useful checkpoints, including clearly identified incomplete
work. Required acceptance checks apply to the integrated candidate rather than
every intermediate patch; the [working loop](loop.md) owns that distinction.

A production authority cut replaces one complete producer/consumer boundary and
removes the superseded authority. Do not keep a shadow runtime for rollback.
Keep task branches and worktrees only for concrete unfinished work to resume
soon. Before removing their only copy, preserve useful unpublished work or
replay material still needed for a maintained claim. Deliberately rejected work
may be discarded. Remove completed task branches and worktrees after inspecting
uncommitted changes and preserving another author's work. Do not retain backup
or evidence branches for published or rejected work. Reuse pool caches
independently of task branch lifetime.

Fetch DREAM and erly upstreams after integrations and rebase promptly when
either has changed. When the session authorizes publication, push coherent,
reviewed batches after appropriate integrated checks; do not wait for a line
count or a large backlog. Never force push main. Retire completed task branches
and worktrees as part of integration.

## Cross-repository work

DREAM consumes erly from ../erly. Change erly in its own repository under its
instructions. Coordinate dependency changes with active DREAM builds, then
rebuild consumers against the selected revision. The
[erly boundary](../stewardship/erly-boundary.md) keeps general BEAM primitives in
erly and DREAM-specific VM policy here.

Publish coupled changes close together in a compatible order, and verify both
repositories at final acceptance. Independent changes can publish separately
when their compatibility is established.
