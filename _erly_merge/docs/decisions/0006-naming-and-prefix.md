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

`erly-*` is the disambiguator: it brands the crates as
belonging to this workspace's design, leaves room for parallel
ecosystems to coexist, and matches the workspace name.

## Decision

All crates in the workspace use the `erly-` prefix:

- `erly-symbols`, `erly-etf`, `erly-beam-format`,
  `erly-source`, `erly-project`.
- `erly-epmd`, `erly-erldist`, `erly-rpc`.
- `erly-types`, `erly-childspec`, etc.
- `erly-rollout`, etc. for applications.
- Salsa adapters use `erly-<base>-salsa`.
- Runtime adapters use `erly-<base>-<runtime>` (e.g.
  `erly-erldist-blocking`).

Module paths inside a crate do not repeat the prefix. The crate
`erly-etf` exposes `erly_etf::Term`, not `erly_etf::etf::Term`.

The `xtask` crate is exempt from the prefix because it is
build-time tooling, not part of the public toolbox.

## Consequences

- Crate names are slightly verbose. `erly-beam-format` is
  longer than `beam-format`. Acceptable; the prefix is the
  identity.
- crates.io publication later (if it happens) lands cleanly
  under the `erly-` namespace.
- `grep erly-` across a downstream codebase identifies all
  erly dependencies in one shot.
- We give up the chance to use bare names like `etf` on
  crates.io. Acceptable; bare names risk collision and convey
  no ownership.
