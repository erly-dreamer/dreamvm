# erly working loop

> Agent-operational. Human contributors: start with `CONTRIBUTING.md`.

How to make progress on erly. Read end-to-end at session start; the
loop is short by design.

Target: <=200 lines. Content over budget is a smell, not a victory.

## At a glance

1. **Read context.** This file, `plan.md`, and any scope doc for
   the crate at hand. (Project-wide bootstrap is auto-loaded by
   the harness; you do not need to fetch it manually.) `backlog.md`
   is consulted only when *Now* completes and you are choosing the
   next item -- not every iteration.
2. **Identify Now.** Find the *Now* item in `plan.md`. Confirm its
   definition of done.
3. **Do the work.** Follow project disciplines (sans-io, layered,
   identity-once, real fixtures).
4. **Verify.** Gates green, scope doc current, real-fixture tests
   where applicable.
5. **Reflect & capture.** Answer the questions in step 5 below in
   writing, before any commit.
6. **Route findings.** Distill answers into the right destinations
   (see step 6 routing table).
7. **Commit.** Work and plan update together.
8. **Repeat.** Return to step 2. If the *Now* item is complete,
   update `plan.md` (move the chunk to *Last completed*) and pull
   the next item -- from *Up next*, or the top-ranked item in
   `backlog.md` that fits the moment -- into *Now*. If the session
   has run long or your understanding of the current task has
   faded, return to step 1 and re-ground before continuing.

If the plan is stale (the *Now* item's definition of done is
already met, sections do not match reality, or *Recent
discoveries* is non-empty from a prior iteration), **stop and
reconcile before doing more work.**

This is an autonomous loop. Work through the steps, commit when
gates pass and a logical unit is complete, and move on. Do not
stop to ask permission for decisions that are within scope. When
something is ambiguous, research and form a judgment rather than
escalating.

**Weak context signal.** If you are unsure about a type signature,
a convention, or the reasoning behind a design decision that you
should know, re-read the relevant scope doc and design docs before
continuing. See the Re-grounding section in AGENTS.md.

## Why this exists

Agents (and humans) drop discoveries when the task is "done."
Bugs found in passing get reported and lost. Self-review gets
skipped. New ideas evaporate. The fix is forcing-function
questions answered in writing, with explicit destinations for
each answer. This loop is that.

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
   minimal? List anything that snuck in beyond the task. When the
   change copies a sibling scope doc as a template (new crate
   buildouts, sibling-pair triplets), open each cited ADR file and
   confirm the citation matches the ADR's actual scope -- the
   template-copy ADR-citation drift pattern (axis-4 batch sweep
   2026-06 found 7 phase-9.5 BIF codec crates miscited ADR 0016)
   is invisible to the gates.
3. What edge cases or failure modes does your code not handle?
   For each: acceptable per the scope doc, or a gap?

**Re-review after fixes**

4. If you applied fixes during this work: did each address the
   root cause or just the symptom? Did you re-run gates after the
   fix? What changed between attempts?

**Goal-fit, not literal-fit**

5. Read the *Now* item again. Does what you produced meet its
   intent (not just its literal wording)? If a reviewer pushed
   back somewhere, where would they push?

**Learnings worth keeping**

6. What did you learn doing this that you didn't know before?
   Were any prior assumptions about the project, OTP, or the
   ecosystem wrong? Where do the durable ones get recorded
   (`by-design.md`, scope doc, memory)?

**Forward-looking**

7. Did you find anything that affects an upcoming plan item?
   Update *Up next* or *Soon* now, or capture in *Open
   questions*.
8. Did any new ideas occur to you that didn't exist when you
   started? Worth recording?

**Review**

9. If this commit lands non-trivial code or multi-file design
   changes, did you dispatch a fresh-eyes code-review subagent
   with the diff and the *Now* item's definition of done? If you
   skipped, write the documented reason -- "trivial doc-only
   edit" or "tiny mechanical follow-up to a just-reviewed
   commit". "It felt routine" is not a documented reason. The
   chunk-boundary review is the discipline that drifts most
   easily; this question forces it to the surface every commit.

   **Buildouts ship as one cohesive commit.** A new crate's
   first release-readiness pass (skeleton + parser + types +
   unit tests + fixtures + oracle) is one commit, not four
   or five per-slice fragments. Commit count after that
   depends on *when* review happens:

   - Review-pre-commit: buildout + fixes ship together, then
     a status-flip + plan-sync commit. Two commits.
   - Review-post-commit: buildout, then a review-fix commit,
     then status-flip + plan-sync. Three commits.

   Either shape is fine; pick based on when review actually
   happens, not on a target commit count. The earlier
   guidance to fragment buildouts into per-slice commits to
   "give Q9 more transitions" was wrong -- it produced
   harder-to-read history without improving review quality.

**Step back**

10. Forget the structure for a moment. If a colleague asked
    "anything else worth knowing before I move on?" -- what
    would you say? Infrastructure annoyances, test-harness
    ergonomics, surprising tooling, peripheral observations
    that did not fit any question above, or observations about
    the process itself. "Nothing" requires an explicit reason;
    "I covered everything in Q1-Q9" is not it -- those are
    scoped, this one is unbounded.

**Closure**

11. Are all answers above routed to a durable destination?
    Anything still floating?
12. Is the plan now in a state where another agent could pick up
    cold and continue?

## Step 6: Route findings to destinations

| Finding                              | Destination                                              |
| ------------------------------------ | -------------------------------------------------------- |
| Bugs / suspicions / surprises        | `plan.md` *Recent discoveries*                           |
| Code-minimality concerns             | Fix in same commit, or *Recent discoveries* with reason  |
| Edge cases / scope gaps              | Crate scope doc TODO, or `plan.md` *Open questions*      |
| Goal-fit gaps                        | Re-do the work, or *Recent discoveries* + new *Up next*  |
| Project / OTP / ecosystem learnings  | `docs/by-design.md`, scope doc, or memory                |
| Wrong prior assumptions              | Update the source doc directly                           |
| Forward-looking insights             | Refine *Up next* / *Soon*, or *Open questions*           |
| New ideas (tactical)                 | *Open questions*                                         |
| New ideas (strategic)                | New ADR or stewardship update; reference from *Open Qs*  |
| Step-back peripheral observations    | Scope-doc *Open questions*, *Up next*, or loop revision  |

After routing, *Recent discoveries* in `plan.md` should be
empty. A non-empty discoveries section after a loop step means
the loop was not followed.

## Boundary escalations

The per-step questions run every iteration. The chunk-boundary
review is one of those questions (Q9 above). One heavier
checkpoint sits on top.

**Phase boundary** (when a phase's last item lands and the next
phase begins): a longer reflection. Five questions:

- What did this phase teach us about how erly wants to be built?
- Does the roadmap still feel right? Any phase to split, merge,
  reorder, or drop?
- Any axes-of-growth observations worth recording?
- Any ADRs to amend or supersede? Any new ADR earned?
- Anything in *Eventually* now sharp enough to promote?

Phase-boundary findings go through the same routing.

## Anti-rot

- **Length budget.** loop.md targets <=200 lines; plan.md targets
  <=250. Queued work that would bloat `plan.md` goes to `backlog.md`
  (cross-cutting) or a crate scope doc (per-crate), not pruned away
  -- the budget separates the rolling plan from the durable queue.
  `backlog.md` has no line budget; the periodic audit grooms it.
- **Stale plan = stop.** A stale plan is worse than no plan.
  Reconcile first; do not work against it.
- **Routine answers = skipping.** If reflection answers start
  looking like boilerplate, you are skipping. The questions exist
  because the answers are usually different.
- **Single stream.** One *Now* item at a time. Parallel work
  streams are not a feature; they are coordination overhead.

## When to revise this loop

When the loop itself is the failure mode -- the questions stop
catching what they were written to catch, or new failure modes
appear that the questions miss. Loop revisions land as ordinary
commits with a brief rationale; significant restructurings earn
an ADR.
