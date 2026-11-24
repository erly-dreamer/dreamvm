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

- [Guides](guides/README.md): the learning path, from a first Rust service
  through cross-language calls, testing, assembly, and deployment. Both
  Rust-first and BEAM-first routes.
- [Concepts](concepts/README.md): why it works this way: the
  [process model](concepts/process-model.md),
  [ownership and lifetime](concepts/ownership-and-lifetime.md),
  [where the two type systems meet](concepts/type-systems.md),
  [scheduling and fairness](concepts/scheduling.md),
  [what BEAM compatibility means](concepts/beam-compatibility.md), and
  [trust and isolation boundaries](concepts/trust-and-isolation.md).
- [Reference](reference/README.md): commands, configuration, compatibility,
  and operational contracts.
- [Glossary](reference/glossary.md): the shared vocabulary.

## Before you rely on it

Four registers answer four different questions. Pick by the question you have.

| Your question | Open |
| --- | --- |
| Will this work for my project at all? | [Known limitations](reference/known-limitations.md): the gaps, with the five that stop most people first |
| Has anyone run the thing I want to build? | [What works end-to-end today](reference/what-works.md): verified scenarios, each naming the test or example that proves it |
| Is this specific OTP module covered? | [BEAM compatibility matrix](reference/beam-compat-matrix.md): per-module coverage, machine-checked against the dispatch tables |
| Will this behave exactly like OTP? | [OTP parity gaps](reference/otp-parity-gaps.md): every known behavioral difference from the pinned release |

When a build, an assembly, or a first run fails, go to
[troubleshooting](guides/troubleshooting.md) instead.

## Contribute and understand the implementation

The rest of the tree is written primarily for maintainers and contributors:

For the implementation sequence, start with the
[performance recovery plan](plans/otp-performance-gap-closure.md) and
[inside-out optimization map](perf/inside-out-optimization-map.md).
Rust interoperability and performance are equal shipping requirements. The
[backlog](process/backlog.md) preserves other unfinished work, while
[performance status](perf/status.md) distinguishes qualified measurements from
prototype evidence. A selected design is a target, not a public availability
claim.


- [Contributing guide](../CONTRIBUTING.md)
- [Design](design/README.md): implementation architecture grouped by
  subsystem, each page carrying a status so a closed program is
  distinguishable from a live one. Start with
  [architecture](design/architecture.md) and
  [runtime operation costs](design/runtime-operation-costs.md).
- [Architecture decisions](decisions/README.md)
- [Per-crate scope documents](crates/README.md): what each crate owns and
  refuses, indexed by architectural layer.
- [Process](process/README.md): [orientation](process/bootstrap.md),
  [current work](process/plan.md), [backlog](process/backlog.md), the
  [working loop](process/loop.md), and the runbooks.
- [Focused maintainer plans](plans/README.md)
- [Project stewardship](stewardship/README.md), including the
  [documentation standard](stewardship/documentation.md)
- [Performance methods and evidence](perf/README.md)

## Adding a page

Put it in the layer that matches the question it answers, and link it from that
layer's index: an unlinked page is an invisible one. A page that teaches a
workflow is a guide even if it is long; a page that lists fields or flags is
reference even if it is short. When a guide and a reference cover the same
ground, the guide should hand off to the reference by name rather than trying
to be complete.
