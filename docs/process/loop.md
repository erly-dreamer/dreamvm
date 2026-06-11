# DREAM working loop

How to make progress on DREAM. Read end-to-end at session start; the
loop is short by design.

Kept short because it is read whole every session: each addition
charges reader cost forever. It changes only through deliberate loop
revisions (see the final section), never incremental accretion.

## At a glance

1. **Read context.** This file, `plan.md`, and any scope doc for
   the crate at hand. (Project-wide bootstrap auto-loads via
   `CLAUDE.md`; you do not need to fetch it manually.) `backlog.md`
   is consulted only when *Now* completes and you are choosing the
   next item -- not every iteration.
2. **Identify Now.** Find the *Now* item in `plan.md`. Confirm its
   definition of done.
3. **Do the work.** Follow project disciplines (BEAM compat,
   layered, identity-once, real fixtures, sans-io where
   applicable).
4. **Verify.** Gates green, scope doc current, real-`.beam`-fixture
   tests where applicable, differential oracle green where
   applicable.
5. **Reflect & capture.** Answer the questions in step 5 below in
   writing, before any commit.
6. **Route findings.** Distill answers into the right destinations
   (see step 6 routing table).
7. **Commit.** Work and plan update together.
8. **Repeat.** Return to step 2. If the *Now* item is complete,
   update `plan.md` (move the chunk to *Last completed*) and pull
   the next item -- from *Up next*, or the top-ranked item in
   `backlog.md` that fits the moment -- into *Now*. If the session
   has run long or your understanding has faded, return to step 1
   and re-ground before continuing.
9. **Anti-coast: when the backlog thins, refill it.** If *Now*,
   *Up next*, and every regular entry in `backlog.md` are all
   resolved or explicitly CONTINGENT / OUT, **do not declare
   done.** Open `backlog.md` *Research threads* and dispatch one.
   Research threads exist because the structured audit misses
   unknown-unknowns; the threads (empirical loops, persona
   smokes, parity sweeps, perf measurement, observability audits)
   are how the project keeps finding the work that the catalog
   doesn't show. The thread's output -- new backlog entries +
   maybe new threads -- becomes the next *Now* candidate. Done
   fires only when both the regular backlog AND the research
   threads are empty.

If the plan is stale (the *Now* item's definition of done is
already met, sections do not match reality, or *Recent discoveries*
is non-empty from a prior iteration), **stop and reconcile before
doing more work.**

This is an autonomous loop. Work through the steps, commit when
gates pass and a logical unit is complete, and move on. Do not
stop to ask permission for decisions that are within scope. When
something is ambiguous, research and form a judgment rather than
escalating.

When a session dispatches work to subagents instead of doing it
inline, `orchestration.md` governs dispatch and integration; this
loop still governs each unit of work, whoever executes it.

**Weak context signal.** If you are unsure about a type signature,
a convention, or the reasoning behind a design decision, re-read
the relevant scope doc and design docs before continuing.

## Why this exists

Agents (and humans) drop discoveries when the task is "done." Bugs
found in passing get reported and lost. Self-review gets skipped.
New ideas evaporate. The fix is forcing-function questions answered
in writing, with explicit destinations for each answer. This loop
is that.

## Step 5: Reflect & capture (the questions)

Answer each in writing in your response, before any commit. "N/A"
answers are allowed but require a one-line reason. Skipping
silently is the failure mode this loop exists to prevent.

**Found-but-not-fixed**

1. Did you encounter anything broken, suspicious, or surprising
   while doing this work (in code, docs, fixtures, or external
   sources)? List each with location and severity. For each: in
   scope to fix now, or recorded for later -- where?

**Self-review of changes**

2. Walk through your changes file by file. For each change: what
   does it do, was it required by the *Now* item, and is it
   minimal? List anything that snuck in beyond the task.
3. What edge cases or failure modes does your code not handle?
   For each: acceptable per the scope doc, or a gap?

**Re-review after fixes**

4. If you applied fixes during this work: did each address the
   root cause or just the symptom? Did you re-run gates after
   each fix? What changed between attempts?

**Goal-fit, not literal-fit**

5. Read the *Now* item again. Does what you produced meet its
   intent (not just its literal wording)? If a reviewer pushed
   back somewhere, where would they push?

**BEAM-compat check**

6. For any change touching BEAM-observable behaviour (bytecode
   execution, BIF semantics, error model, distribution wire
   format): is the differential oracle still green? If you
   regenerated the oracle, did you audit the diff and capture the
   reason in the commit message?

**Learnings worth keeping**

7. What did you learn doing this that you didn't know before?
   Were any prior assumptions about OTP, BEAM, or the ecosystem
   wrong? Where do the durable ones get recorded (scope doc,
   memory, an upstream OTP issue)?

**Forward-looking**

8. Did you find anything that affects an upcoming plan item?
   Update *Up next* or *Soon* now, or capture in *Open questions*.
9. Did any new ideas occur to you that didn't exist when you
   started? Worth recording?

**Review**

10. If this commit lands non-trivial code or multi-file design
    changes, did you dispatch a fresh-eyes code-review subagent
    with the diff and the *Now* item's definition of done? If you
    skipped, write the documented reason -- "trivial doc-only
    edit" or "tiny mechanical follow-up to a just-reviewed
    commit". "It felt routine" is not a documented reason.

    **Buildouts ship as one cohesive commit.** A new crate's
    first scope-ready pass (skeleton + parser / interpreter /
    BIFs + unit tests + fixtures + oracle) is one commit, not
    four or five per-slice fragments. Commit count after that
    depends on when review happens:

    - Review-pre-commit: buildout + fixes ship together, then a
      status-flip + plan-sync commit. Two commits.
    - Review-post-commit: buildout, then a review-fix commit,
      then status-flip + plan-sync. Three commits.

**Step back**

11. Forget the structure for a moment. If a colleague asked
    "anything else worth knowing before I move on?" -- what
    would you say? Infrastructure annoyances, test-harness
    ergonomics, surprising tooling, peripheral observations.
    "Nothing" requires an explicit reason.

**Closure**

12. Are all answers above routed to a durable destination?
    Anything still floating?
13. Is the plan now in a state where another agent could pick up
    cold and continue?

## Step 6: Route findings to destinations

| Finding                              | Destination                                              |
| ------------------------------------ | -------------------------------------------------------- |
| Bugs / suspicions / surprises        | `plan.md` *Recent discoveries* (transient, distilled at end of loop step into the right durable home) |
| Decided-but-not-now queued work      | `backlog.md` (cross-cutting) or scope-doc *Deferred* (per-crate) with a one-line survey pointer in `backlog.md` |
| Code-minimality concerns             | Fix in same commit, or *Recent discoveries* with reason  |
| Edge cases / scope gaps              | Crate scope doc TODO, or `plan.md` *Open questions*      |
| Goal-fit gaps                        | Re-do the work, or *Recent discoveries* + new *Up next*  |
| BEAM-compat divergences              | Differential oracle audit + commit-msg note + scope doc  |
| Project / OTP / ecosystem learnings  | Scope doc, design doc, upstream OTP issue, or memory     |
| Wrong prior assumptions              | Update the source doc directly                           |
| Forward-looking insights             | Refine *Up next* / *Soon*, `backlog.md`, or *Open questions* |
| New ideas (tactical)                 | *Open questions* or `backlog.md` if already decided      |
| New ideas (strategic)                | New ADR or stewardship update; reference from *Open Qs*  |
| Step-back peripheral observations    | Scope-doc *Open questions*, `backlog.md`, or loop revision |

After routing, *Recent discoveries* in `plan.md` should be empty.

## Boundary escalations

The per-step questions run every iteration. The chunk-boundary
review is one of those questions (Q10). One heavier checkpoint
sits on top.

**Milestone boundary** (when a milestone's last crate lands and
the next milestone begins): a longer reflection. Five questions:

- What did this milestone teach us about how DREAM wants to be
  built?
- Does the roadmap still feel right? Any milestone to split,
  merge, reorder, or drop?
- Any axes-of-growth observations worth recording?
- Any ADRs to amend or supersede? Any new ADR earned?
- Any deferred items in scope docs now sharp enough to commit?

Milestone-boundary findings go through the same routing.

**Smoke-test discipline** (see `smoke-test-discipline.md`): for any
milestone where the obvious metrics say "ready" but you want
adversarial confirmation, dispatch persona-driven smoke tests
before declaring done. The pattern was high-signal during the
design exploration; it remains high-signal at implementation
milestones.

## Anti-rot

- **Length budget.** `plan.md` targets <=250 lines: it is rewritten
  every session, and the budget is the overflow valve -- queued work
  that would bloat it goes to `backlog.md` (cross-cutting) or a
  crate scope doc (per-crate), not pruned away. `backlog.md` has no
  line budget; grooming rides milestone boundaries (and the
  occasional maintainer-triggered cross-cutting audit). loop.md
  carries no numeric budget: it changes only through deliberate
  revisions, and each revision defends its reader cost in review.
- **Stale plan = stop.** A stale plan is worse than no plan.
  Reconcile first; do not work against it.
- **Routine answers = skipping.** If reflection answers start
  looking like boilerplate, you are skipping. The questions exist
  because the answers are usually different.
- **Single stream at the plan level.** One *Now* item at a time.
  Execution may fan out across subagents (see `orchestration.md`),
  but a second plan-level stream is coordination overhead, not a
  feature.

## When to revise this loop

When the loop itself is the failure mode -- the questions stop
catching what they were written to catch, or new failure modes
appear the questions miss. Loop revisions land as ordinary commits
with a brief rationale; significant restructurings earn an ADR.
