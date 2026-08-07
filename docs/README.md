# DREAM documentation

New to DREAM? Read [Why DREAM](concepts/why-dream.md) for what the project is and who it
helps, then [your first DREAM service](guides/getting-started.md) to build
something. The [project README](../README.md) has a runnable example you can
try in under a minute.

If a term is unfamiliar, the [glossary](reference/glossary.md) defines the Rust, BEAM,
and DREAM-specific vocabulary these pages share.

## How this tree is organised

Four layers, by the question you are asking:

| Layer | Answers | Where |
| --- | --- | --- |
| **Guides** | "How do I do X?" | [`guides/`](guides/README.md) |
| **Concepts** | "Why does it work this way?" | [`concepts/`](concepts/README.md) |
| **Reference** | "What exactly does this do?" | [`reference/`](reference/README.md) |
| **Internals** | "How is it built, and why was it decided?" | design, decisions, crates, stewardship |

The first three are written for people using DREAM. The fourth is written for
people changing it. A user should never need an internal plan or a crate scope
document to complete a supported workflow.

## Start here

- [Guides](guides/README.md) — the learning path, from a first Rust service
  through cross-language calls, testing, assembly, and deployment. Both
  Rust-first and BEAM-first routes.
- [Concepts](concepts/README.md) — why it works this way: the
  [process model](concepts/process-model.md),
  [ownership and lifetime](concepts/ownership-and-lifetime.md),
  [where the two type systems meet](concepts/type-systems.md),
  [scheduling and fairness](concepts/scheduling.md),
  [what BEAM compatibility means](concepts/beam-compatibility.md), and
  [trust and isolation boundaries](concepts/trust-and-isolation.md).
- [Reference](reference/README.md) — commands, configuration, compatibility,
  and operational contracts.
- [Glossary](reference/glossary.md) — the shared vocabulary.

## Before you rely on it

- [What works end-to-end today](reference/what-works.md) — verified scenarios, each with
  the test or example that proves it.
- [Known limitations](reference/known-limitations.md) — user-visible gaps and what is not
  supported.
- [OTP parity gaps](reference/otp-parity-gaps.md) — every known behavioral difference
  from the pinned OTP release.
- [Troubleshooting](guides/troubleshooting.md) — build, assembly, and first-run
  problems.

## Contribute and understand the implementation

The rest of the tree is written primarily for maintainers and contributors:

- [Contributing guide](../CONTRIBUTING.md)
- [Architecture](design/architecture.md), the target
  [runtime authority protocols](design/runtime-authority-protocols.md), and
  [roadmap](design/roadmap.md)
- [Architecture decisions](decisions/README.md)
- [Project stewardship](stewardship/README.md), including the
  [documentation standard](stewardship/documentation.md)
- [Per-crate scope documents](crates/README.md)
- [Performance methods and evidence](perf/README.md)
- [Repository orientation](process/bootstrap.md),
  [current work](process/plan.md), [focused maintainer plans](plans/),
  [backlog](process/backlog.md), and the [working loop](process/loop.md)
- [Checkpoint and restore research contract](design/future/checkpoint-restore.md), a
  later-wave design rather than a currently supported feature
- [Upstream issues](process/upstream-issues.md) and
  [ecosystem footguns](process/upstream-footguns.md)

## Adding a page

Put it in the layer that matches the question it answers, and link it from that
layer's index — an unlinked page is an invisible one. A page that teaches a
workflow is a guide even if it is long; a page that lists fields or flags is
reference even if it is short. When a guide and a reference cover the same
ground, the guide should hand off to the reference by name rather than trying
to be complete.
