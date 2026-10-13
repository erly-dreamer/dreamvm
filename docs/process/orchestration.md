# Parallel work and integration

Use parallel agents when work can proceed independently or when a read-only
review can run beside implementation. Sequential work remains simpler when
tasks touch the same crate, public API, generated file, or design decision.

## Invariants

- One maintainer owns integration and final design decisions.
- The main checkout may carry the active work branch. Inspect its branch and
  worktree before acting; do not reset it to `main` or require green branch
  checkpoints.
- Every worker knows whether it shares a filesystem or has an isolated
  worktree. Shared workers must not edit overlapping files.
- Parallel Cargo builds use separate on-disk target directories. Follow the
  worktree setup in [AGENTS.md](../../AGENTS.md); never place full workspace
  targets on the RAM-backed `/tmp` filesystem.
- An empty pool target may be reflink-seeded from the main checkout. Reset
  uses a durable pending marker while invalidating path-sensitive workspace
  packages after that copy, and retries interrupted invalidation before
  accepting a populated target as warm. Do not bypass
  `scripts/agent-pool-reset.sh` by copying a target directory manually.
- Existing worktree changes belong to their author. Inspect and preserve them.
- In a shared checkout, the integrator owns the Git index and commits. Restore
  historical files with `git restore --source REF --worktree`, since
  `git checkout REF -- PATH` also stages them for the next commit.
- A result is not accepted until its integrated candidate passes the required
  checks. Intermediate branch checkpoints may be incomplete or known-red.
- Runtime authority replacements follow ADR 0048. Workers may prepare
  unreachable precursors in parallel, but one owner performs each production
  switch and deletes the replaced authority. Do not integrate a production
  shadow, selector, or compatibility backend for comparison or rollback.

## Dispatch a bounded task

A useful brief contains:

- one concrete outcome and its boundaries;
- the files or subsystem to inspect;
- the crate scope document and ADRs that govern the work;
- whether the task is read-only or may edit files;
- focused verification commands;
- a request to report unresolved bugs, API friction, and documentation drift.

Prefer read-only parallel audits when implementation already has uncommitted
changes. For editing tasks, divide work by non-overlapping ownership boundaries
and state those boundaries explicitly.

For a substantial bounded implementation, start with the observable outcome,
then state the files and decisions the worker owns, its verification request,
and the shared resources reserved to the integrator. Set Luna reasoning to
xhigh explicitly instead of relying on a default. Keep the initial brief short;
add constraints when an observed miss or a material correctness risk calls for
them. After implementation, request an independent Luna review of the outcome
and diff. Use a bounded Sol-medium review for initial calibration and complex
or risky changes; once review evidence supports trusting the Luna review, do
not repeat it by default. One integrator owns design and acceptance. A
designated operator holds the exclusive shared-cache lease and executes
requested builds, tests and comparative measurements serially.

Let the author and operator coordinate mechanical compile repairs directly.
The author freezes source before each check; the operator reports the terminal
result and releases the hold. The integrator owns checkpoints and design
decisions, rather than relaying each compiler error. A `cargo xtask` command
can compile changing runtime dependencies too; use a suitable existing xtask
executable for documentation-only checks or obtain the same source freeze.

The C1/C3 recovery calibration followed this sequence. Luna xhigh found an
effectful trace-destroy retry bug and a missing scheduler-adapter accounting
proof; Sol medium found no additional defect in those bounded cuts. Carry the
observed retry and accounting risks into similar briefs, and add constraints
when a concrete review or test result exposes a miss.

For the shared construction cut, a short ownership and outcome brief lets
Luna derive the record-layout join. Fresh Luna review catches eligibility and
header-only extent defects; Sol medium finds no additional lifetime defect.
Keep resource retirement review bounded to the changed custody boundary.
For source-derived native qualifiers, ask the operator to run the real fixture
acceptance law early. Source inspection alone misses register ordering and
instruction-shape assumptions, even after review.
Before writing a new-route law, verify the pinned BEAM opcode and the
production selector's chosen BIF body and outcome, then execute through the
fixture's real slot context with its matching module owner, process heap and
explicitly installed VM registries. This catches a tail-only opcode, a
yielding body on a synchronous path, or a context missing the registry needed
for trace selection.
For generated runtime laws, reuse the fixture's scheduler bootstrap, including
its pinned OTP wrapper dependencies. Require actual native effects and a
backedge, not merely artifact binding or generated entry. Inspect typed lender
refusals when binding succeeds but invocation does not. Keep shared source
holds bounded to the affected binary build, then release independent writers
even when the runtime law remains red.

For closed-loop recovery, verify where the real wrapper nominates native
entry before asserting operation counts or native error coverage. Preserve
the first stop in temporary diagnostics; a later successful Return can hide
it. Compile early to resolve actual API types, and let Luna handle mechanical
repairs. Passing loop coverage does not justify more opcode work when paired
CPU shows the per-site bridge still wraps ordinary semantic dispatch.

For source admission, inspect both committed BEAM fixtures before naming the
missing operation. Erlang guard syntax can lower differently from an IR
example, and an append loop can have a different frame shape from a counter
loop. Compare preserved behavior against the revision before speculative
edits, since a recent checkpoint may already contain the mistake. Report the
fixture and original planner result in the first failed law.

For moving-heap cursors, ask fresh Luna review to prove forward progress as
well as memory safety across collection between production-sized slices.
The scalar cons-span review finds reachable starvation when collection
discards a derived cursor and repeatedly restarts the same prefix. Reject
that candidate when its repair restores the setup it aims to remove or
requires a larger root handoff. A short outcome brief is sufficient for
this review; no integrator-designed fix or extra Sol review is needed to
accept a concrete rejection.

Run the real boundary laws before treating a clean source review as proof.
Counter source reviews miss a stale successor coordinate that the real
callback-error law exposes in canonical replay. Luna diagnoses and repairs
the join; targeted Sol medium finds no additional debit or custody defect.
Keep the supplied-invocation and same-IP replay boundary in similar briefs,
while leaving routine test-data and exhaustive enum repairs to Luna.

For the direct synchronous counter cut, fresh Luna review catches a missing
opcode debit when exception settlement bypasses same-IP replay. Targeted
Sol medium finds no additional custody defect after that correction. Require
the narrow forced-allocation-retry law before accepting the result; source
review and a compiled consumer do not establish exercised retry behavior.
Keep routine admission lookup review with Luna when exact generation,
product and Pending/refusal laws cover the changed boundary.

For the generic CallExt completion cut, a short outcome brief let Luna derive
the request-owned promotion boundary without an integrator-written API design.
Independent route review and the real fixture run exposed missing VM registry
and trace-generation context in the test setup. The focused helper compile then
caught root-visitor arity and nested projection-result mismatches that source
review had missed. Integration review found that descriptor-adding imports
could still miss the in-place append and that a declined append reopened the
full source twice. The bounded movement law passed with the real callback,
holder and X0 visibly moved before settlement, then replaying without a second
callback. Four focused term laws passed for descriptor-adding append and
allocation-refusal rollback. Keep this sequence: derive from the outcome,
compile the real helper early, and preserve explicit source-freeze boundaries.

For native effect joins, let Luna identify the existing routing owner before
designing a bridge. Short term and resident-service borrows must end before
the original dispatcher enters a BIF. Luna review and compilation qualify the
context join; bounded Sol review adds value when arbitrary calls can replace
active native state. Require exact owner, generation and successor validation,
paid-phase custody and module restoration on every exit. A numeric instruction
position alone does not prove that native execution can continue.

Fresh Luna review of the implemented CallExt join catches a signal-drain
handoff that clears paid custody before ordinary reconciliation can retire
the completed source. An outcome brief asking for exact completion versus
handoff is enough to expose this error; the integrator need not predesign
the patch. Include the ordinary successful-instruction postlude in that
brief, and require a real completion and handoff law before qualification.
Freeze dependency files as well as the tested crate when authors share a
checkout, then let the sole operator compile the complete join.

The first CallExt fixture showed why aggregate counters and source review are
not enough: first and last runtime operation outcomes prevented a false
diagnosis of where the generated suffix exited. Check the compiler plan as
well as pinned disassembly. The bounded fixture shape can move value
validation to the target while preserving effect order. Its real law now
proves the completed result, one generated caller, one CallExt completion,
one after-effect handoff and two CallExt opcode debits. Reuse the real
positive-cost `list_to_tuple/1` pending-build law for canonical Dispatcher BIF
debit and no-replay evidence, and the `++/2` law for the zero-cost
continuation-owned case. The generic loop and performance remain separate,
unqualified work.

The immutable/dynamic qualification split also inverted a cost refusal
predicate, rejecting valid zero-debit sites. Luna implementation and review
missed the inversion. The focused real loop law caught the regression, and
bounded Sol-medium review traced it to the negated
predicate before it was corrected. For similar shared native-proof changes,
compare refusal conditions explicitly before and after the edit, including
their truth tables, and retain bounded Sol-medium cross-review for that shared
boundary.

Keep bounded Sol review for original-slot ownership and emitted outcome
mapping until real effect laws cover those joins. Routine fixture and
container changes stay with Luna.

When a native callback bypasses the ordinary dispatch loop, trace its produced
request through the actual consumer before changing an ordinary-loop gate.
An inline admission can own fallback custody without publishing the holder
that scheduler materialization expects, so handing the bare request to that
consumer produces a typed stale-request refusal. Keep eligible invocation and
fitting settlement in the original Dispatcher loan; when canonical scheduler
settlement is needed, promote the admission once and carry the produced
invocation with it. Require an end-to-end producer-to-consumer law, since
ordinary dispatch tests and successful compilation do not exercise this join.

After the behavior law passes, measure the maintained workload on frozen
ordinary and candidate products against pinned OTP. Put the comparison and
deletion stop condition in the outcome brief. A green narrow law does not
establish full-workload activation or performance; judge the paired
complete-operation evidence against the current code per
`docs/stewardship/performance.md`, and delete the candidate when it is slower
or its gain does not pay for its complexity.

For a complete native loop brief, require the worker to identify which selected
scalar sources actually remain in generated code. A passing entry and backedge
law can still send the decrement, frame work and tail edge through canonical
callbacks. Review that small call shape before describing the structural cut
as complete. Let Luna diagnose emission and harness defects, then use bounded
Sol review for pointer provenance, owner restoration and loop-carried role
generations. Shared callback inputs must stay shared in Rust. An identity
effect can hide stale argument bindings after roots receive new role labels;
use one admitted nonidentity transfer with a suffix exit to verify that join.
Keep exhaustive enum and feature-composition repairs with Luna. Measure
before expanding qualification, and preserve failed evidence without retaining
the rejected engine.

Use the production work budget in an integration law before designing a
semantic cache. A helper-only cache law can pass while the real operation has
no reuse. Ask the worker to demonstrate the hit within one original loan and
fresh qualification after movement before accepting the optimization.

Keep Sol review for authority changes spanning crates. Luna backend review
finds exact artifact/head selection defects, while the targeted Sol review
identifies the module-generation grant conflict beneath per-artifact bindings.
That distinction changes the ownership design; successful local emission tests
do not establish multi-artifact generation custody or runtime behavior.
For the shared generation-owner cut, Luna review finds no confirmed defect,
but Sol medium catches a lookup that stops at the first different artifact
and allocates duplicate views. Require repeated exact-view reuse and unchanged
accounting in that regression law, and retain targeted review for custody cuts.

For paired semantic-root admission, keep the brief focused on the paired
receipt, atomic root publication, singular fallback, and the complete-operation
threshold. Fresh Luna review caught a test that bypassed the Process producer
and seeded identity directly; require the real lease-validated producer and a
fresh fixture that reaches pairing after ordinary singleton admissions. Sol
medium found that both pending roles must be canonicalized before expanding
the pair. The focused laws then preceded the bounded interleaved full-row
measurement; the retained result is a useful local CPU gain, not overall
performance recovery.

For scoped semantic-source cuts, Luna source reviews establish that nonmoving
root fulfillment only writes the separate holder placeholder. Bounded Sol
review catches a different owner: a physical heap loan does not freeze mutable
VM wire identity. Preserve its existing snapshot boundaries while sharing the
physical source. Ask the author to derive a purpose-specific callback under
one backend borrow, including hidden source-opening helpers; reentering the
current context would conflict with its `RefCell` loan. Review the actual
producer and consumer before claiming a setup reduction.

For the scoped semantic root-bank cut, a brief naming the complete operation
and GC boundary lets Luna discover the lender and implement the join without
an integrator-written patch plan. Fresh Luna review catches allocation and
rollback distinctions. Bounded Sol review catches error-origin erasure when
the consolidated driver merges admission, fulfillment and advance failures;
Luna then repairs the mapping. Review the original outcome arms when replacing
a multi-stage protocol, including error categories and attempted-work receipts.
Migrate existing refusal laws to the new consumer rather than retaining tests
that only exercise the removed handoff. Use a private test fault hook when the
new ownership boundary intentionally removes an injectable callback.

Review every outcome of a retained producer when extracting its consumer
driver. Fresh Luna review catches a rooted-hash shortcut that handles only
hash capacity and completion, omitting child-root and other workspace
requests. Keep one shared service and receipt loop. Root review also catches
a new differential test silently passing when pinned OTP is absent; require
the oracle before claiming coverage. The bounded Sol review finds no further
custody defect in the repaired implementation.

Assess a simpler design separately from its measured speed. Deleting an
unnecessary conversion or clarifying custody can justify retention without
a material gain, provided correctness and regression evidence support it.
Keep the original experimental threshold and result visible; a design win
does not establish the broader performance recovery goal.

For source-bound native loop work, name the canonical IR action transfers in
the brief. Asking only for symbolic roles lets an author rebuild incomplete
clobber and frame rules. Fresh Luna review catches that gap and capability
escape; keep both with Luna. Reserve bounded Sol review for the join between
generated capacity checks, original allocation refusal and slot ownership.
Require a concrete checkpoint after that join is settled instead of another
round of general source inspection.

Do not delegate interpretation of project instructions, final architecture, or
integration responsibility. The primary maintainer reads governing documents,
adjudicates conflicting findings, and verifies the combined result.

## Supervise without ceremony

- Check agent state and the worktree when progress appears stale.
- When an agent stops mid-task, compare the diff with the original brief before
  deciding whether to continue, discard, or redispatch.
- Send a short continuation message when the task is still clear. Rewriting the
  whole brief can cause duplicate work.
- Check whether the worker is running before sending that continuation. A
  message to a completed worker does not resume it; use `followup_task` to
  start its next turn with the existing context.
- Collect concrete findings before releasing the worker. Route them through the
  [working loop](loop.md) so they do not remain only in an agent transcript.

For shared-checkout work, read fresh `git status --short` before reporting
whether files are dirty. `git diff --name-status BASE..HEAD` describes the
historical range, not the current worktree. Resolve workload answers from the
fixture or its recorded oracle rather than inferring them from a numeric
parameter; for example, the ring fixture returns `50` for
`ring:run/2 1000 50000`.

## Integrate

- Inspect the worker's diff and commits before applying them.
- Resolve API and architecture questions before mechanical conflicts.
- Commit useful branch progress promptly on the active work branch. A checkpoint
  may be incomplete, fail an affected test, or be unsuitable for merging
  by itself when its commit message makes that state clear. Do not create a
  routine stash, recovery branch, or second integration branch, and do not
  require later squashing or history curation.
- Run targeted affected tests while assembling checkpoints. When they form an
  integrated candidate, use risk-matched checks for the behavior they join.
  For a file 02 runtime-authority candidate, run the relevant semantic and
  feature-composition checks, then batch `just gate` and workspace nextest on
  the combined result. Run one serialized `just preflight` before accepting the
  complete file 02 switch and deletion series.
- Check `git status`, recent history, and worktree state after integration.
- Remove obsolete branches or worktrees only after confirming their commits are
  present on the accepted work branch or `main` and no uncommitted work remains.

Use a fresh-eyes review for concurrency, unsafe code, public API changes, or a
large multi-file design. A review should receive the intended outcome and the
diff, not a narrative that tells it what conclusion to reach.

## Cross-repository work

DREAM consumes erly from `../erly/`. Change erly in its own repository and
follow its local instructions. Do not edit the live erly checkout while other
DREAM builds are using it; land erly changes at a quiet point, then rebuild
DREAM against the resulting revision.

The ownership boundary is documented in
[`erly-boundary.md`](../stewardship/erly-boundary.md). Keep general BEAM
primitives in erly and DREAM-specific VM policy in this repository.
