# Process

How work on DREAM gets picked up, sequenced, and finished. This directory is
for maintainers and agents; nothing here is needed to *use* DREAM.

## Start here

- [Bootstrap](bootstrap.md): resume work without an earlier session's context:
  current posture, buildout state, environment prerequisites, and pointers into
  the rest of the tree.
- [The working loop](loop.md): the loop for implementation, documentation, and
  maintenance work: what to read before changing a crate, and what "done"
  means.
- [Current direction](plan.md): what the project is working on now.
- [Runtime delivery](../plans/runtime-architecture-ceiling-removal.md): the
  shared interop and performance sequence, with focused plans for each boundary.
- [Backlog](backlog.md): the durable queue of unfinished work. Entries are
  deleted when they land, not marked done.

## Working with others

- [Orchestration](orchestration.md): when parallel agents are worth it and how
  the worktree pool is arranged.

## Runbooks

Step-by-step procedures for work that is rare enough to need written steps and
consequential enough that improvising is expensive.

- [OTP bump procedure](otp-bump-procedure.md): moving the pinned BEAM
  toolchain, including fixture and oracle regeneration.
- [Cluster ops smoke plan](cluster-ops-smoke-plan.md): the cluster-operation
  scenarios and the tests that cover each.
- [Stress and soak plan](stress-soak-plan.md): the manual soak rigs for
  failures short test runs do not surface.

## Discipline

- [Smoke-test discipline](smoke-test-discipline.md): why a green suite is not
  the same as a working user journey.

## Upstream

- [Upstream issues](upstream-issues.md): findings worth reporting to OTP,
  with the reproducer and reference release for each.
- [Ecosystem footguns](upstream-footguns.md): surprising BEAM-ecosystem
  behaviour discovered the hard way, recorded so it is discovered only once.

## Related

Durable rules live in [stewardship](../stewardship/README.md); decisions live
in [decisions](../decisions/README.md); focused programs live in
[plans](../plans/README.md).
