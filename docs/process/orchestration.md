# Parallel work and integration

Use parallel agents when work can proceed independently or when a read-only
review can run beside implementation. Sequential work remains simpler when
tasks touch the same crate, public API, generated file, or design decision.

## Invariants

- One maintainer owns integration and final design decisions.
- The main checkout stays on `main` and is green at commit boundaries.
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
- A merged result is not complete until the integrated tree passes the required
  checks.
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

Do not delegate interpretation of project instructions, final architecture, or
integration responsibility. The primary maintainer reads governing documents,
adjudicates conflicting findings, and verifies the combined result.

## Supervise without ceremony

- Check agent state and the worktree when progress appears stale.
- When an agent stops mid-task, compare the diff with the original brief before
  deciding whether to continue, discard, or redispatch.
- Send a short continuation message when the task is still clear. Rewriting the
  whole brief can cause duplicate work.
- Collect concrete findings before releasing the worker. Route them through the
  [working loop](loop.md) so they do not remain only in an agent transcript.

## Integrate

- Inspect the worker's diff and commits before applying them.
- Resolve API and architecture questions before mechanical conflicts.
- Run the focused tests that prove each task, then `just gate` on the combined
  result. For an ADR 0048 production switch, run workspace nextest after the
  focused checks. Run one serialized `just preflight` after the complete
  direct-cutover integration and deletion series, rather than after each
  precursor merge.
- Check `git status`, recent history, and worktree state after integration.
- Remove obsolete branches or worktrees only after confirming their commits are
  present on `main` and no uncommitted work remains.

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
