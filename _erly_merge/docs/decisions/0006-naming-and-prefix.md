# 0006: Naming and prefix

Status: Accepted
Date: 2026-05-07

## Context

A workspace of focused crates needs a consistent naming
convention. Without one, the crate list reads like an unrelated
collection ("etf", "beam-format", "symbols", "erldist") and
crates.io publication later (if it happens) faces namespace
ambiguity with the broader Rust ecosystem.

`beam-*` is the most descriptive prefix but is risky for
crates.io: it implies coverage broader than what this workspace
provides, and would conflict with any future BEAM-ecosystem crate
that picks the same name.

`rizer-*` is the disambiguator: it brands the crates as
belonging to this workspace's design, leaves room for parallel
ecosystems to coexist, and matches the workspace name.

## Decision

All crates in the workspace use the `rizer-` prefix:

- `rizer-symbols`, `rizer-etf`, `rizer-beam-format`,
  `rizer-source`, `rizer-project`.
- `rizer-epmd`, `rizer-erldist`, `rizer-rpc`.
- `rizer-types`, `rizer-callgraph`, etc.
- `rizer-hcr-safety`, `rizer-observer`, etc. for applications.
- Salsa adapters use `rizer-<base>-salsa`.
- Runtime adapters use `rizer-<base>-<runtime>` (e.g.
  `rizer-erldist-blocking`).

Module paths inside a crate do not repeat the prefix. The crate
`rizer-etf` exposes `rizer_etf::Term`, not `rizer_etf::etf::Term`.

The `xtask` crate is exempt from the prefix because it is
build-time tooling, not part of the public toolbox.

## Consequences

- Crate names are slightly verbose. `rizer-beam-format` is
  longer than `beam-format`. Acceptable; the prefix is the
  identity.
- crates.io publication later (if it happens) lands cleanly
  under the `rizer-` namespace.
- `grep rizer-` across a downstream codebase identifies all
  rizer dependencies in one shot.
- We give up the chance to use bare names like `etf` on
  crates.io. Acceptable; bare names risk collision and convey
  no ownership.
