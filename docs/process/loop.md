# Working loop

Use this loop for implementation, documentation, and maintenance work. It is a
guard against lost findings, not a reporting ritual.

## Work a coherent batch

- Inspect the worktree and recent commits before editing.
- Read [plan.md](plan.md), the relevant [focused maintainer plan](../plans/),
  crate scope document, and any ADR that owns the boundary being changed.
- Work in the stated priority order, including large or difficult efforts.
  Take substantial, coherent batches through complete consumer boundaries.
  Size and uncertainty call for research and sustained implementation, not
  substitution with easier work or a queue of independently validated
  microtasks. Address a blocker when one prevents progress; independent work
  can proceed alongside that remediation. Make reasonable reversible decisions
  without waiting for routine confirmation.
- For a correctness bug, prefer a focused failing regression or external
  compile proof. For a performance hypothesis, start with a small real workload,
  output agreement, and a baseline/candidate measurement. Add the missing
  regression coverage after the approach proves useful, before accepting it as
  a permanent change. Do not build a test framework to evaluate a reversible
  spike.
- Treat a focused failure that reproduces on its exact command as real evidence.
  Fix it before claiming an integrated candidate, but do not hold a branch
  checkpoint open merely to make an incomplete path green. If it is known red,
  briefly name the failure and next step in the commit body; diagnosis can
  follow. Record a nonreproducing failure or one proved unrelated with its exact
  command and result; do not widen that evidence into broad-suite hunting or an
  early preflight.
- Keep unrelated changes intact. Record nearby problems instead of widening a
  focused change into a risky refactor.
- Classify the documentation effect before editing: public behavior, public
  API, maintainer-only contract, future design, or none. Follow the
  [documentation standard](../stewardship/documentation.md), and include the
  relevant guide, example, reference, or rustdoc when users will observe the
  change.
- Use focused checks during implementation to answer concrete questions.
  Validate the affected code as a coherent batch, not each small edit or
  checkpoint independently. Commit branch checkpoints promptly when they
  preserve useful progress, even when the work is incomplete or a known red
  remains. A checkpoint is recovery and collaboration history, not an
  integration claim; it does not require
  `just gate`, workspace nextest, or preflight capability. Ordinary checkpoints
  need no status ledger or command transcript; only a known red needs a brief
  failure and next-step note.
- When several checkpoints form an integrated candidate, run the risk-matched
  checks for the behavior they join. For a runtime authority cut, run its
  affected semantic, resource, and feature-composition checks, then batch
  `just gate` and workspace nextest.
  Run one serialized `just preflight` at final integrated acceptance or an
  explicit release boundary. Do not use broad sweeps as the iteration loop.
- Review an integrated candidate for accidental API growth, stale comments,
  missing error context, and claims unsupported by tests. Preserve exact OTP
  behavior and safety at the accepted boundary even when intermediate branch
  history is incomplete.
- Keep useful checkpoint commits in branch history. Do not require a second
  branch, squash, or retrospective rework merely to make intermediate commits
  independently mergeable.

Parallel work follows [orchestration.md](orchestration.md). Give subagents
coherent independent outcomes, avoid overlapping edits, and keep design
decisions with the integrating maintainer. Every subagent brief names the
documentation classification and the public or maintainer surfaces it owns.

## Test build class

Choose validation by the question. A focused perf command may take less time
and answer more than a broad test run. Use it early when speed, copying, or
contention is the uncertainty. Use affected tests when ordering, roots,
cancellation, errors, or lifetime are the uncertainty. Expand checks when a
retained change crosses those boundaries, then run integrated validation once
the pieces work together. There is no fixed tests-first or perf-last sequence.

The workspace test profile uses `opt-level = 1` with debug assertions and
overflow checks enabled. Interpreter workloads retain their original inputs,
oracles, deadlines, and resource limits. Full nextest and preflight remain the
acceptance checks. Separate dev builds, including external SDK consumers, use
their own build profiles; qualify timing observations by the actual executable
class. Required optimized release checks and foundation safety checks remain
part of their existing stages.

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
audit any oracle update before accepting the integrated candidate. For
non-trivial concurrency, unsafe code, public API, or multi-file design changes,
use a fresh-eyes review before considering the integrated result complete.

## Re-ground during the work

Reread [AGENTS.md](../../AGENTS.md) after compaction, at a new session, and
before choosing the next major batch during a long session. Follow its
re-grounding instructions before editing or dispatching work. Also stop and
reread when a signature, invariant, ownership boundary or prior decision
becomes uncertain. Correct stale direction in the existing plan; do not
rebuild a detailed activity ledger.
