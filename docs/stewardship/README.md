# Stewardship

These pages define the project-wide rules used to evaluate features, fixes,
refactors, and release work. They are written for maintainers and contributors.
Current priorities live in [the plan](../process/plan.md), unfinished work lives
in the [focused maintainer plans](../plans/) and
[backlog](../process/backlog.md), and architectural decisions live in the
[ADRs](../decisions/README.md).

## Find the relevant rule

- [Posture](posture.md) explains what DREAM is, who it serves, and its current
  pre-1.0 stage.
- [Goals and non-goals](goals-and-non-goals.md) lists the outcomes DREAM works
  toward and the work it declines.
- [Scope and completeness](scope-and-completeness.md) distinguishes a
  principled scope boundary from unfinished work.
- [BEAM compatibility](beam-compatibility.md) defines observable compatibility
  and the differential-testing discipline.
- [Trust model](trust-model.md) describes what each crate tier trusts and why an
  in-process VM is not a hostile-tenant boundary.
- [Resilience](resilience.md) covers errors, malformed input, runtime
  invariants, and graceful degradation.
- [Performance bar](performance-bar.md) defines how performance claims and
  optimization decisions are measured.
- [Simplicity](simplicity.md) sets the readability and abstraction bar.
- [Documentation](documentation.md) defines the public documentation ladder,
  audience bridges, information architecture, voice, and same-change
  documentation requirement.
- [Test discipline](test-discipline.md) covers real `.beam` fixtures,
  differential oracles, and regression tests.
- [Ecosystem citizenship](ecosystem-citizenship.md) covers OTP source,
  canonical formats, version pins, the
  [upstream issue register](../process/upstream-issues.md), and the
  [ecosystem footgun checklist](../process/upstream-footguns.md).
- [The erly boundary](erly-boundary.md) decides whether a primitive belongs in
  erly or in DREAM's VM assembly.

## Apply the rules

- If work advances a stated goal and respects the project constraints, proceed.
- If it conflicts with a stated non-goal, decline it and link to the owning
  explanation.
- If it changes BEAM-observable behavior, verify the pinned OTP behavior and
  add or update the differential coverage.
- If the pages do not cover a consequential, durable design choice, research
  it and record the decision in the appropriate stewardship page or ADR.
  Routine maintenance does not need a new policy document.

These pages are not release notes, issue trackers, or marketing copy. Keep them
focused on durable rules. Git history records how the implementation arrived at
its current state.
