# Working loop

Use this loop for implementation, documentation, and maintenance work. It is a
guard against lost findings, not a reporting ritual.

## Work a coherent slice

- Inspect the worktree and recent commits before editing.
- Read [plan.md](plan.md), the relevant [focused maintainer plan](../plans/),
  crate scope document, and any ADR that owns the boundary being changed.
- Choose the smallest slice that produces a useful, testable result. Make
  reasonable reversible decisions without waiting for routine confirmation.
- Prefer a failing regression or external compile proof before fixing a bug.
- Treat a focused failure that reproduces on its exact command as an
  actionable bug and fix it in the owning slice. Record a nonreproducing
  failure or one proved unrelated with its exact command and result; do not
  widen that evidence into broad-suite hunting or an early preflight.
- Keep unrelated changes intact. Record nearby problems instead of widening a
  focused change into a risky refactor.
- Classify the documentation effect before editing: public behavior, public
  API, maintainer-only contract, future design, or none. Follow the
  [documentation standard](../stewardship/documentation.md), and include the
  relevant guide, example, reference, or rustdoc when users will observe the
  change.
- Run focused checks while iterating, `just gate` before each commit, and
  `just preflight` at integration or release checkpoints.
- For the ADR 0048 direct-cutover arc, run workspace nextest after each
  production authority switch and one serialized `just preflight` after the
  integrated switch and deletion series. Do not use preflight as the
  iteration loop for its inactive precursors.
- Review the final diff for accidental API growth, stale comments, missing
  error context, and claims unsupported by tests.
- Commit the coherent slice and continue while safe in-scope work remains.

Parallel work follows [orchestration.md](orchestration.md). Give subagents
bounded independent tasks, avoid overlapping edits, and keep design decisions
with the integrating maintainer. Every subagent brief names the documentation
classification and the public or maintainer surfaces it owns.

## Route what you find

Fix clear local defects in the current slice. Place unresolved work once, in
the narrowest durable owner:

| Finding | Destination |
| --- | --- |
| Cross-cutting bug or decided feature | [backlog.md](backlog.md) |
| Crate-specific limitation or deferred work | The crate's [scope document](../crates/) |
| Durable architectural decision | An [ADR](../decisions/) |
| Compatibility evidence or invariant | The owning design, stewardship, or scope document |
| Upstream bug or documentation gap | [Upstream issues](upstream-issues.md) and the owning scope or test |
| Surprising ecosystem behavior | [Upstream footguns](upstream-footguns.md) |

Git history owns completed chronology. Do not leave `DONE` entries, status
diaries, commit hashes, or old implementation phases in maintained docs.

## Review questions

Use the questions that fit the risk of the change:

- Does the result meet the user or maintainer task, not merely the literal edit?
- Did the work expose a bug, missing feature, or awkward public API?
- Do values returned by one public operation pass naturally to the next?
- Are error, cancellation, shutdown, and failure semantics explicit?
- Does a real fixture, differential oracle, doctest, integration test, or
  external consumer prove the important behavior?
- Are comments and docs describing current contracts rather than construction
  history?
- Can a Rust-first or BEAM-first reader reach a smallest useful example and
  learn the unfamiliar vocabulary needed to use the changed behavior?
- Can another maintainer resume from code, tests, the plan, and durable docs
  without this session transcript?

For BEAM-observable changes, compare behavior with the pinned OTP release and
audit any oracle update. For non-trivial concurrency, unsafe code, public API,
or multi-file design changes, use a fresh-eyes review before considering the
slice complete.

## Re-ground when needed

Stop and re-read when a signature, invariant, ownership boundary, or prior
decision becomes uncertain. If the plan is stale, correct its high-level
direction once; do not rebuild a detailed activity ledger. A few minutes of
rediscovery is cheaper than maintaining duplicate status systems.
