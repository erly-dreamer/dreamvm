# 0001: Layered architecture, enforced

Status: Accepted
Date: 2026-05-26

## Context

DREAM is a multi-crate workspace. At v0.1 the crate count is small
(11); by v0.5 it grows to ~30 (per
`~/projects/dreamvm-docs/crate-map/`). Without a structural rule,
multi-crate workspaces accrete cycles and accidental upward
dependencies that compound into "everything depends on everything"
within a year.

erly enforces a layered architecture via `cargo xtask check-layers`.
The discipline has been load-bearing for that workspace: it catches
real layering mistakes during review, and contributors reach for
the right crate to extend rather than hooking back into a higher
layer.

DREAM inherits the same discipline. The layer map for DREAM is
distinct from erly's (DREAM has its own runtime tiers: foundation,
subsystem, IR, interpreter, top-level, binary) but the enforcement
mechanism is the same shape.

## Decision

Every runtime crate is assigned an integer layer in
`crates/xtask/src/main.rs::layer_map`. A crate at layer N may
depend on workspace crates at layer **less than or equal to N**
(same-layer DAGs allowed; no upward dependencies). Build-time and
test-only crates (`xtask`, `dreamvm-test-harness`,
`dreamvm-test-fixtures`, `dreamvm-bif-macro`) are exempt and named
in the excluded set.

**Dev-dependencies and build-dependencies are exempt from layer
enforcement** (added v0.2). The `cmd_check_layers` walk in xtask
skips `cargo_metadata::DependencyKind::Development` and
`DependencyKind::Build` entries when iterating a package's
dependencies. Reason: dev-deps and build-deps do not enter the
published runtime dep graph; a trybuild compile-pass test in a
layer-6 crate that pulls in a layer-7 crate (e.g.
`dreamvm-bif-erlang` exercising `#[bif]` against
`dreamvm-interp::ProcessImpl<P>`) is correct usage and would
otherwise trip a false-positive layer violation. Named-crate
exemptions remain for crates whose entire purpose is test/build
tooling and whose presence as a runtime dep would itself be an
error.

`cargo xtask check-layers` is the enforcement tool. It runs in
`just gate` (pre-commit) and `just preflight` (pre-push).

Layer numbers are conventional but stable; renumbering invalidates
docs. Sub-layers are explicit and declared by giving siblings the
same layer number.

The v0.1 layer assignments (from `crates/xtask/src/main.rs`):

- Layer 4: `dreamvm-term`, `dreamvm-loader` -- foundation crates
  consuming only erly crates.
- Layer 5: `dreamvm-atom-table`, `dreamvm-error` -- subsystems
  building on `dreamvm-term`.
- Layer 6: `dreamvm-ir`, `dreamvm-bif-erlang` -- IR + BIF surface
  consuming layer-5 subsystems.
- Layer 7: `dreamvm-interp`, `dreamvm` -- interpreter + top-level
  library facade.
- Layer 8: `dreamvm-cli` -- binary.

Later milestones add new layers as needed (e.g., layer 9 for
distribution-tier crates at v0.3+, JIT layer at v0.4+).

## Consequences

- Dependency direction is enforced; cycles and back-edges fail at
  CI rather than at review.
- Adding a new crate requires picking a layer in the xtask map,
  which forces thinking about where it belongs.
- The layer map is a small surface to keep current and is the
  authoritative answer to "where does this crate sit?".
- Crate-level doc comments that disagree with the map are rot;
  the map wins.
- Same-layer dependencies are tooling-allowed but remain a code-
  review prompt: when two siblings share *types*, the type usually
  belongs in a lower layer. When they share *services* (one
  consumes another), a same-layer DAG edge is the natural shape.
  Reviewers judge which case applies.
