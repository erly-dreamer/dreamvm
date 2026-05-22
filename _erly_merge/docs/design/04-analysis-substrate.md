# 04: The analysis substrate

This doc describes the reusable analysis *substrate* tier -- the generic
BEAM type-analysis machinery rizer hosts -- and the line between it and
analysis *policy*, which belongs to an analysis application rather than
to rizer. It is the architectural frame behind `rizer-types` (ADR 0027)
and the crates that build on it.

## Where this came from

rizer's sister project `diarizer` is a working static analyzer for the
BEAM languages (Erlang / Elixir / Gleam). Much of what a static analyzer
contains is *not* analyzer-specific: a type lattice, a normalized
program representation, a call graph, signature inference. These are
generic building blocks any BEAM type-aware tool would want -- a
refactoring engine, a documentation generator, an LSP, a metrics tool --
and they fit rizer's charter (production-grade building blocks for BEAM
tool builders). Per CLAUDE.md the projects may borrow in either
direction; diarizer is not an authority rizer matches, and rizer's design
stands on its own. The substrate is being built in rizer so that any tool
-- including a future analyzer -- composes it rather than reinventing it.

A survey of what such a tool needs found that rizer already ships almost
the entire foundation: the format readers (`rizer-etf`,
`rizer-beam-format`, oracle-backed), source parsing (`rizer-source`),
identity (`rizer-symbols`), and per-language trees (`rizer-erl-ast`,
`rizer-core-erlang`, `rizer-elixir-quoted`, `rizer-elixir-dbgi`,
`rizer-gleam-cache`). The genuinely-missing piece is the **type lattice**.

## The line: substrate (reusable) vs policy (application)

The boundary that matters is **fact-computing vs judgment**:

- **Substrate (rizer, generic, future `erly-*`).** Machinery that
  computes *facts* about a program: its normalized shape, who calls whom,
  the inferred type of a function. None of this is opinionated about what
  constitutes a "problem." A hover provider, a doc generator, and a
  discrepancy checker all want the same facts.
- **Policy (the application).** Machinery that renders *judgments*: this
  is a bug, at this severity, suppressed here, presented this way. The
  specific rule set, severity profiles, baselines, suppression syntax,
  and the CLI / LSP surface are the analyzer's product. They stay in the
  application; rizer does not host them.

This maps onto the `erly-` / `rizer-` direction in
`docs/design/00-overview.md`: the substrate is the generic-building-block
side; policy is the analysis-specific side.

## No salsa in the substrate

A static analyzer's incrementality (re-analyze only what an edit
affects) is a real concern, and diarizer uses salsa for it today. Two
findings move it out of rizer's substrate:

1. **It is a pipeline concern, not a lattice concern.** The type lattice
   is a pure value algebra; it has no inputs to invalidate. Incremental
   recomputation lives in the layers that *produce and consume* types.

2. **The dependency graph is explicit.** A static analyzer computes the
   call graph and module dependency graph as first-class artifacts; the
   natural recompute unit (the call-graph SCC, the module) is coarse and
   known. Content-hash caching plus explicit dependency edges gives
   incremental recompute without salsa's per-query machinery -- and for
   the dominant batch / CI workload, salsa is overhead. The maintainer
   has committed to a salsa-free analyzer.

The consequence for rizer: the substrate is plain values and plain
functions (ADR 0002 / 0003), and the `-salsa` adapter crates that
ADR 0003 anticipated for an incremental consumer have no consumer in
view -- they are not being built. salsa stays out of the workspace.

## The substrate tier (dependency order)

Each layer needs the one above it. Only the first is being built now; the
rest are **shaped here, built when a consumer is in view** (a foundation
with no consumer is hard to certify "complete" per
`docs/stewardship/scope-and-completeness.md`, and the realistic validator
for the IR and inference is an analyzer we are not yet wiring).

1. **`rizer-types`** -- the set-theoretic BDD lattice. ADR 0027; scope
   doc `docs/crates/rizer-types.md`. **Shipped ready (v0.1).** Its
   companion `rizer-types-stdlib` carries the OTP-faithful signature
   corpus.

1b. **`rizer-spec-lower`** -- the semantic bridge from parsed Erlang type
   syntax (`rizer-erl-ast::TypeExpr` / `rizer-spec::SpecDb`) to lattice
   `Type`s. The reusable lowering every spec-aware consumer needs: the
   stdlib generator, the inference layer (lifting declared `-spec`s as
   upper bounds), an LSP spec-hover, a lattice-based spec-diff. Built as
   its own crate rather than buried in the stdlib generator, because the
   lowering (~1k-1.5k lines: a `TypeExpr` walker with type-variable
   scoping, `when`-constraint binding, user-type/opaque body resolution)
   is reusable IR-critical machinery. Scope doc
   `docs/crates/rizer-spec-lower.md`.

2. **A faithful unified IR** (working name `rizer-ir`). A normalized,
   cross-language program representation: modules, functions, clauses,
   patterns, expressions, specs, with provenance / source-mapping. The
   design imperative is **faithfulness**: unlike an analysis-tuned IR
   that discards what one analysis ignores, the substrate IR preserves
   information and leaves lossy widening to the layers on top. It is a
   projection *over* rizer's existing per-language trees, which remain
   the source of truth; per-language lift bridges populate it. This is
   the keystone above the lattice and the main open design problem of the
   tier.

3. **A call graph over the unified IR.** Generalizes today's
   `rizer-callgraph` (which walks Core Erlang, so Erlang-shaped) to all
   three languages uniformly. When this lands, the IR-callgraph is the
   reusable surface; the Core-Erlang callgraph is subsumed or kept as a
   special case.

4. **Signature inference.** Constraint generation + call-graph-SCC
   fixpoint over the IR and the lattice, consuming `-spec` upper bounds
   where present. It computes facts (function signatures), not judgments;
   an LSP hover or a spec suggester wants it as much as a checker does.
   Convergence widening (set-size collapse, tuple-arity widen,
   iteration limit) is configuration here; the bounded BDD-growth limits
   live on the lattice ctx (ADR 0027).

5. **The substrate half of dataflow.** The abstract-interpretation type
   walk and the per-function control-flow graph are substrate; the
   *emission* of specific discrepancy findings is policy and stays in the
   application.

## What stays in the application (not rizer)

- The rule definitions and their dispatch -- the specific checks are the
  analyzer's product.
- Severity profiles, configuration schema, baselines, suppression
  syntax.
- Presentation: human / JSON / SARIF / LSP rendering, the CLI.
- The persistent analysis-result cache. It is reusable infrastructure but
  not BEAM-domain (a content-addressed KV store), so it is not a rizer
  foundation; and it is the analyzer's incremental spine once salsa is
  gone.
- Identity and project/file modelling are *already* rizer's
  (`rizer-symbols`, `rizer-project`, `rizer-source`); an analyzer's
  salsa-shaped "database" crate dissolves into these once salsa is
  dropped.

## Status and sequencing

`rizer-types` (+ `rizer-types-stdlib`) is the current substrate work; see
`docs/process/plan.md` for the immediate item and `docs/design/02-roadmap.md`
for the tier's place in the roadmap. Items 2-5 are anticipated entries
with the trigger named above: build when an analyzer (or another concrete
consumer) is being wired onto the substrate, so the design is validated
against real use rather than guessed.
