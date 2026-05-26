# erly

**Production-grade Rust primitives for BEAM/OTP/Erlang/Elixir/Gleam.**

A foundational layer of focused crates: format parsers (BEAM, ETF,
crashdump, DETS, disk_log, ETS snapshot, cover, fprof, eprof),
identity types (atoms, modules, terms, type lattice), protocol
state machines (distribution, EPMD, cluster strategies, dist
pools), node and cluster participation, OTP-equivalent libraries
(genserver, supervisor, application runtime), BIF wrappers
(rpc, code, pg, global, sys, system_info, process_info, file,
io), profiler clients (cprof, eprof, fprof, msacc), tracing
(trace, ttb, tracer-client), and an OTP-driven test harness.

Each crate is meant to stand on its own, compose cleanly with the
others, and be reached for in production-like scenarios within
its declared scope. Identity types flow without conversion noise;
foundations do not impose runtime or framework choices on
consumers; layered architecture is enforced.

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

`erly` is one piece of a larger landscape. For things outside
its scope:

- **Embedding Rust in Erlang/Elixir** -- use `rustler`. We are
  the inverse direction.
- **A new BEAM-targeting language** -- use Gleam. We serve
  languages; we do not compete with them.
- **A Rust-built LSP for Erlang** -- use ELP (the Erlang
  Language Platform from WhatsApp). We may produce LSP servers
  for our own analysers; we are not an LSP framework.
- **Static analysis for production Erlang/Elixir** -- use
  Dialyzer or eqWAlizer. We provide primitives a static analyser
  can be built on.
- **In-cluster diagnostics from inside an Erlang shell** -- use
  the OTP observer application and `recon`. We provide
  cluster-side introspection from outside the cluster, not from
  within it.

