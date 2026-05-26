# The smoke-test discipline

A methodology that emerged across the DREAM design exploration's
closure sessions. The pattern proved high-signal across five
persona-driven runs; capturing it here as it remains applicable
to chunky implementation milestones (where the doc set is the v0.2
crate scope, the implementation handoff, or the external-adopter
walkthrough rather than the design exploration).

The canonical reference is
`~/projects/dreamvm-docs/process/smoke-test-discipline.md`. This
doc summarises the discipline for the workspace; reach for the
canonical reference for the full history.

## The discipline in one sentence

**Simulate the consumer of a doc set; let the consumer's stuck
points expose the gaps that per-topic and per-phase reviews miss.**

## When to use it

After a chunk reaches "looks ready" by all the obvious metrics --
gates green, oracle green, per-crate scope doc updated, code-
review subagent satisfied -- but before declaring the milestone
met. The smoke test is the adversarial validation of the readiness
claim.

Specifically when the headline goal is "X could use this work to
do Y." If X is the next implementor, simulate them at chunk
boundary. If X is an external evaluator considering DREAM,
simulate them walking the docs. If X is a maintainer being handed
the project, simulate them onboarding.

## The pattern

For each persona:

1. **Brief the agent as the persona, not as a reviewer.** Give
   them the persona's goal (e.g., "implement the v0.2 process
   model; write the first commits"), the persona's context (what
   they know, what they don't), and the docs they would read.
2. **Read-only.** No edits. The agent's job is to identify where
   they would get stuck, not to fix gaps.
3. **Specific deliverables.** Ask for: a per-area READY /
   AMBIGUOUS / BLOCKED verdict, a list of concrete stuck points,
   a "what I would do next if everything were resolved" sketch.
4. **Multiple personas in parallel.** Each finds different gaps.

## Why per-topic reviews miss what smoke tests find

Per-topic reviewers check internal consistency of their assigned
topic. Cross-doc reviewers check pairwise consistency. Neither
simulates **using the docs end-to-end for the thing they are for**.

The gaps smoke tests find are typically of these shapes:

- **Cross-doc shape decisions never spelled out.** Two docs each
  reference an interface that lives in neither.
- **"On contact" assumptions left ambiguous.** "The implementor
  will pick this" -- but the implementor needs to commit before
  starting, not after.
- **Layer / dependency surprises.** The doc says crate X is at
  layer 4 and depends on crate Y at layer 5; only the implementor
  notices the inversion.
- **API shapes that work in isolation but conflict in composition.**

## When to dispatch personas

Use one or more of these personas based on the chunk's shape:

- **Day-1 v0.X implementor.** They are starting v0.X from a clean
  slate; do the docs give them enough to write the first commits?
- **Day-30 v0.X implementor.** They are mid-arc; do the docs hold
  up when the simplistic shapes give way to integration?
- **Next-milestone implementor.** They are starting v0.X+1; do
  the current docs commit enough about boundaries that the
  transition is unambiguous?
- **External adopter.** They are evaluating DREAM for production;
  do the docs answer their hard questions (licensing, support,
  bus factor, deployment shape)?
- **Maintainer onboarding.** They are picking up DREAM cold; do
  the docs put them in the right state to make decisions?

Five personas in total during the closure arc each surfaced ~5
substantive gaps. Five is plenty; one is sometimes enough.

## How to act on smoke-test findings

The persona's verdict per area (READY / AMBIGUOUS / BLOCKED) maps
to:

- **READY**: ship.
- **AMBIGUOUS**: the doc is unclear; the gap is fixable in the
  same session. Land the fix; re-run the persona.
- **BLOCKED**: the doc is missing a load-bearing decision. The
  decision is either a "commit on contact" item that gets resolved
  before the milestone declares ready, or a deferred item with a
  concrete engineering reason in the scope doc's *Deferred*
  section.

Smoke tests are an **adversarial sanity check**, not a separate
review pass. A milestone that ships *despite* unresolved BLOCKED
items from a smoke test is one that the next implementor will
inherit broken.
