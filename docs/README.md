# DREAM Documentation

DREAM is a BEAM virtual machine written in Rust. It runs Erlang, Elixir, and
Gleam applications and lets Rust code join the same VM as native processes,
built-in functions, durable grains, and supervised services.

The documentation starts with a feature tour and splits into four areas. Start
where your question lives:

| Area | Answers | Start here |
| --- | --- | --- |
| **Features** | "What can DREAM do today?" | [features.md](features.md) |
| **Guides** | "How do I get this done?" | [guides/README.md](guides/README.md) |
| **Concepts** | "How does DREAM think about this?" | [concepts/README.md](concepts/README.md) |
| **Reference** | "What is the exact contract?" | [reference/README.md](reference/README.md) |
| **Stewardship** | "What is DREAM aiming for and how is it built?" | [stewardship/README.md](stewardship/README.md) |

## Pick your starting point

- **Explore features:** [Features overview](features.md) gives a plain-English
  tour of everything DREAM ships today, with small code excerpts and the best
  starting links for each capability.
- **New to DREAM:** [Install DREAM](guides/install.md), then walk through
  [Getting started](guides/getting-started.md).
- **Coming from Rust:** [Coming from Rust](guides/coming-from-rust.md)
  introduces processes, mailboxes, and supervision in Rust terms, then points
  into [Embedding DREAM](guides/embedding.md),
  [Standalone `erly-*` crates](guides/standalone-erly-crates.md), and the
  [Rust SDK reference](reference/rust-sdk/README.md).
- **Coming from Erlang, Elixir, or Gleam:**
  [Coming from BEAM](guides/coming-from-beam.md) covers running existing tools
  and releases on DREAM, adding Rust functions, and testing against OTP, then
  routes to [Elixir with Rust](guides/elixir-with-rust.md),
  [Erlang with Rust](guides/erlang-with-rust.md), and
  [Gleam with Rust](guides/gleam-with-rust.md).
- **Operating DREAM in production:**
  [Operations deployment](reference/operations/deployment.md),
  [Distributed clusters](guides/distributed-clusters.md),
  [Observability](guides/observability.md), and the
  [Operations reference](reference/README.md#operations).
- **Checking compatibility:** [Features overview](features.md),
  [BEAM compatibility matrix](reference/beam-compat-matrix.md),
  [OTP implementation differences](reference/otp-implementation-differences.md),
  and [Known limitations](reference/known-limitations.md).

## Documentation map

- **[Features overview](features.md):** a capability-by-capability tour of
  everything DREAM ships today, paired with runnable excerpts and direct links
  to examples, guides, and reference pages.
- **[Guides](guides/README.md):** task-oriented walkthroughs for installation,
  embedding, Rust/BEAM interop, supervision, durable grains, script sandboxes,
  Phoenix LiveView, standalone `erly-*` crates, testing, performance, and
  troubleshooting.
- **[Concepts](concepts/README.md):** the mental models behind DREAM, including
  the BEAM process model, scheduling, ownership and lifetimes, type systems,
  trust and isolation, virtual actors, and BEAM compatibility.
- **[Reference](reference/README.md):** exact contracts for the `dreamvm` CLI,
  `dreamvm.toml` configuration, the Rust SDK, native lints, operations,
  conformance suites (OTP, Elixir, Phoenix, Gleam), and the glossary.
- **[Stewardship](stewardship/README.md):** project posture, goals and
  non-goals, compatibility and safety principles, performance and test
  discipline, and documentation standards.
- **[Examples](../examples/README.md):** 14 progressive Rust, Erlang, Elixir,
  Gleam, and LiveView projects that pair with the guides.

For contributor setup and repository checks, see
[CONTRIBUTING.md](../CONTRIBUTING.md).
