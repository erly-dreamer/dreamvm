# 0009: Same-layer DAGs are allowed; only upward deps are forbidden

Status: Accepted (amends ADR 0001)
Date: 2026-05-07

## Context

ADR 0001 declared a layered architecture enforced by
`cargo xtask check-layers`. Its decision text said "a crate at
layer N may only depend on workspace crates at layers strictly
less than N," and a later consequence bullet added "a crate cannot
depend sideways on a sibling at the same layer."

Two things became visible while authoring the `rizer-beam-format`
scope doc and skeleton:

1. **The architecture doc (`docs/design/01-architecture.md`) was
   written with a different rule in mind.** It placed `rizer-etf`
   and `rizer-beam-format` together at layer 2 -- "format
   readers" -- and explicitly noted (in the Sibling rules
   section) that "`rizer-beam-format` depends on `rizer-etf`, not
   the reverse." Under ADR 0001's strict rule that layout is a
   sibling-dep violation. Under a relaxed rule (no upward deps;
   same-layer DAGs allowed) it is exactly the natural shape
   ("format readers form a DAG; some compose others").
2. **The strict rule's stated benefit does not apply here.** The
   ADR 0001 commentary defends the rule by saying the
   inconvenience "is the signal to push the shared dependency
   down a layer." That defense applies to *shared types* between
   sibling crates -- when two crates need to talk about the same
   value, the value lives at a lower layer. It does not apply to
   *services consumed* between sibling crates: `rizer-beam-format`
   does not share types with `rizer-etf`, it consumes ETF as a
   service. The strict rule has no architectural benefit in the
   service-consumption case; it only forces cascade-renumbers
   wherever a "uses" relationship exists between same-tier
   crates.
3. **Cargo already prevents cycles.** The actual safety property
   the layer rule guarantees is "no upward deps" -- which by
   itself is enough to rule out cycles when combined with cargo's
   own DAG check. The strict rule additionally rules out
   *acyclic* same-layer deps, which is overshoot.

The strict rule had not yet bitten because no two same-layer
crates had landed together. The first attempt (rizer-beam-format
landing alongside rizer-etf at layer 2) made the contradiction
visible. The choices were: cascade-renumber the architecture doc
(and every future "uses" relationship between same-tier crates),
or relax the rule to match the doc's original intent.

## Decision

ADR 0001's layer rule is amended:

> A crate at layer N may depend on workspace crates at layer
> *less than or equal to* N. The rule that
> `cargo xtask check-layers` enforces is: no upward
> dependencies. Same-layer dependencies are allowed; cycles are
> caught by cargo itself when the workspace is built.

Concretely, `cmd_check_layers` rejects a dependency edge only
when `dep_layer > pkg_layer`. The previous `dep_layer >= pkg_layer`
form is replaced.

The "siblings within a layer share a layer number" guidance from
ADR 0001 is preserved: crates in the same conceptual tier (format
readers, protocol state machines, runtime adapters) keep the same
layer number. What changes is that those siblings may consume one
another so long as the consumption graph is acyclic. Cycles are
not new (cargo refuses them today); the change is that we no
longer pretend a same-layer DAG is a violation.

ADR 0001 stays "Accepted" -- its core decision (layered
architecture, enforced) is unchanged. The strict-sibling clause
is the part this ADR amends. ADR 0001 will gain a header note
pointing here.

## Consequences

- The architecture-doc layout that places format-reader siblings
  together at layer 2 is now coherent. `rizer-etf` and
  `rizer-beam-format` are siblings; `rizer-beam-format` consumes
  `rizer-etf`; no rule violation.
- The recent reconcile commit (which moved `rizer-beam-format`
  to layer 3) is reverted in the same commit that lands this
  ADR: scope doc layer claim returns to 2, layer_map entry
  returns to 2, architecture-doc diagram returns to its
  pre-reconcile shape, roadmap Tier column for affected crates
  reverts.
- Same-layer-dep code review still happens, but as judgement
  rather than tooling. When two siblings start sharing types,
  reviewers ask whether the type belongs in a lower layer. The
  layer rule is no longer the prompt.
- Cycles continue to be impossible (cargo enforces) -- the
  guarantee the original rule was nominally about is not
  weakened.
- A future relaxation that allows upward deps would need a new
  ADR; this amendment is narrowly about the same-layer case.

## What this does not say

This ADR does not weaken the requirement that every workspace
crate appear in the layer map. The `MissingLayerMap` check in
`cmd_check_layers` still fires when a crate is added without an
entry. Layer assignment remains an explicit choice, just no
longer auto-cascading on "uses" edges between same-tier crates.

It does not declare that all "uses" edges between same-tier
crates are good design. It says they are tooling-allowed; review
remains the place where their architectural quality is judged.
