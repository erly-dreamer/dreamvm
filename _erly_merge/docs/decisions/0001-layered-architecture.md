# 0001: Layered architecture, enforced

Status: Accepted (sibling clause amended by ADR 0009)
Date: 2026-05-07

## Context

`rizer` is a multi-crate ecosystem intended to grow into many
focused units. Without a structural rule, dependency graphs in
multi-crate workspaces accrete cycles and accidental upward
dependencies, which compound into "everything depends on
everything" within a year.

The sister project `diarizer` enforces a layered architecture via
`cargo xtask check-layers`. It has paid off: the rule has caught
real layering mistakes during reviews, and contributors reach for
the right crate to extend rather than hooking back into a higher
layer.

## Decision

Every runtime crate is assigned an integer layer in
`crates/xtask/src/main.rs::layer_map`. A crate at layer N may
depend on workspace crates at layer *less than or equal to* N
(see ADR 0009 for the same-layer-DAG amendment to the original
strictly-less-than rule). The single hard rule the tool enforces
is: **no upward dependencies.** Build-time crates (`xtask`,
codegen crates) are exempt.

`cargo xtask check-layers` is the enforcement tool. It runs in CI
and as part of `cargo xtask preflight`.

Layer numbers are conventional but stable; renumbering invalidates
docs. Sub-layers (e.g. siblings within a layer) are explicit and
declared by being given the same layer number.

## Consequences

- Dependency direction is enforced; cycles and back-edges fail at
  CI rather than at review.
- Adding a new crate requires picking a layer, which forces
  thinking about where it belongs.
- The layer map is a small surface to keep up to date and is the
  authoritative answer to "where does this crate sit?".
- Crate-level doc comments that disagree with the map are rot;
  the map wins, the doc gets updated.
- Same-layer dependencies are tooling-allowed (per ADR 0009),
  but they remain a code-review prompt: when two siblings share
  *types*, the type usually belongs in a lower layer. When they
  share *services* (one consumes another), a same-layer DAG edge
  is the natural shape. Reviewers judge which case applies.
