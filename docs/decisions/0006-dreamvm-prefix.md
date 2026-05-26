# 0006: The `dreamvm-` prefix

Status: Accepted
Date: 2026-05-26

## Context

DREAM ships as a multi-crate workspace. Crate names need to be
consistent: prefix-less names risk collision with general-ecosystem
crates (a `vm` or `interp` crate has a real chance of conflicting
with something on crates.io); too-broad prefixes (`beam-*`,
`erlang-*`) imply coverage broader than DREAM's actual scope and
would conflict with future BEAM-ecosystem crates that pick the same
shape.

erly uses `erly-` for the same reasons (ADR 0006 of that workspace).
DREAM picks `dreamvm-` for analogous reasons: it brands the crates
as DREAM's, leaves room for parallel ecosystems to coexist, and
matches the workspace name and the brand (DREAM is rendered as
"DREAM" in branding, "dreamvm" in code).

The `~/projects/dreamvm-docs/naming.md` exploration considered
`dream-` and `drm-` and settled on `dreamvm-` -- `dream-` is too
common a word and risks confusion; `drm-` is awkward and easily
misread as DRM (Digital Rights Management).

## Decision

All crates in the workspace use the `dreamvm-` prefix:

- `dreamvm-term`, `dreamvm-atom-table`, `dreamvm-error`,
  `dreamvm-loader`, `dreamvm-ir`, `dreamvm-interp`,
  `dreamvm-bif-erlang`, `dreamvm`, `dreamvm-cli` (v0.1).
- `dreamvm-bif-macro`, `dreamvm-mailbox`, `dreamvm-process`,
  `dreamvm-sched`, `dreamvm-gc`, `dreamvm-resources` (v0.2).
- `dreamvm-distribution`, `dreamvm-node`, `dreamvm-ets`,
  `dreamvm-code-server`, ... (v0.3+).
- `dreamvm-jit-cranelift`, `dreamvm-rust-process`,
  `dreamvm-types`, ... (v0.4+).

The top-level library crate is named `dreamvm` (without a suffix).
This is the embeddable library API; downstream consumers depend on
it as `dreamvm`.

Module paths inside a crate do not repeat the prefix. The crate
`dreamvm-term` exposes `dreamvm_term::Term`, not
`dreamvm_term::term::Term`.

The `xtask` crate is exempt from the prefix because it is build-
time tooling, not part of the public surface. Test-infrastructure
crates use the prefix (`dreamvm-test-harness`,
`dreamvm-test-fixtures`) because they may eventually be consumed by
external test code.

## Consequences

- Crate names are slightly verbose. `dreamvm-bif-erlang` is longer
  than `bif-erlang`. Acceptable; the prefix is identity.
- crates.io publication later (if it happens) lands cleanly under
  the `dreamvm-` namespace.
- `grep dreamvm-` across a downstream codebase identifies all DREAM
  dependencies in one shot.
- The top-level `dreamvm` crate has the cleanest name; the others
  all carry the prefix. This is the right ergonomic: consumers
  embedding the VM type `use dreamvm::Vm` and the internal crates
  stay clearly internal.
