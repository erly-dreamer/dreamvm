# rizer

**Production-grade Rust crates for BEAM tool builders.**

A deliberately small, growing ecosystem of focused crates for
people building tools that touch the BEAM and BEAM-based languages
(Erlang, Elixir, Gleam): static analyzers, deployment systems,
observability agents, language servers, forensic tools, custom
RPC clients. Each crate is meant to stand on its own, compose
cleanly with the others, and be reached for in production-like
scenarios within its declared scope.

Coverage spans BEAM file formats, the Erlang distribution
protocol, project introspection, identity types, source trees,
type lattices, hot code reload safety, cluster introspection, and
analysis primitives. The shape grows as applications demand;
foundations come first, applications validate them.

See `docs/README.md` for navigation,
`docs/stewardship/README.md` for goals and non-goals,
`docs/design/00-overview.md` for the planned tier map, and
`docs/design/02-roadmap.md` for the per-crate sequence and scope.

## For agents and contributors

`CLAUDE.md` / `AGENTS.md` is the project bootstrap loaded
automatically by agentic tooling -- read it first for project
posture, disciplines, and common pitfalls. Then
`docs/process/bootstrap.md` for current-state orientation,
environment prerequisites, and pointers into the rest of the doc
tree. `docs/process/loop.md` and `docs/process/plan.md` drive
day-to-day work.

## Status

Pre-1.0. No backwards-compatibility commitments. Each crate's
publication to crates.io is gated per-crate on (1) hitting 1.0
per its scope doc, and (2) a real external consumer asking for
it. See `docs/decisions/0007-versioning-and-stability.md`.

## See elsewhere for

`rizer` is one piece of a larger landscape. For things outside
its scope:

- **Embedding Rust in Erlang/Elixir** -- use `rustler`. We are
  the inverse direction.
- **A new BEAM-targeting language** -- use Gleam. We serve
  languages; we do not compete with them.
- **A Rust-built LSP for Erlang** -- use ELP (the Erlang
  Language Platform from WhatsApp). We may produce LSP servers
  for our own analysers; we are not an LSP framework.
- **Static analysis for production Erlang/Elixir** -- use
  Dialyzer, eqWAlizer, or `diarizer`. We provide primitives a
  static analyser can be built on.
- **In-cluster diagnostics from inside an Erlang shell** -- use
  the OTP observer application and `recon`. We provide
  cluster-side introspection from outside the cluster, not from
  within it.

## Sister project

Many of the disciplines here were forged in `diarizer`
(`~/projects/diarizer`), a static analyzer for the BEAM languages.
The two repos are not coupled; code may be borrowed in either
direction, but they are free to diverge.
