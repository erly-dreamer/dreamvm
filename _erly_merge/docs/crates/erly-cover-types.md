# erly-cover-types

- **Tier:** 4
- **Phase:** 9 (coverage story)
- **Status:** ready (v0.1)
- **Depends on:** `erly-symbols` (tier 1, `Atom`), `erly-erl-rewrite`
  (tier 3, `BranchLabel` / `BranchKind` for branch sites).

## What this crate is

The shared coverage **data model**: `CoverageSnapshot` and its sub-types
(`ModuleCoverage`, `FunctionCoverage`, `ClauseCoverage`, `LineCoverage`,
`BranchCoverage`) plus the `CoverageMode` / `CoverPath` enums that a snapshot
carries. These are the typed output of a live coverage capture
(`erly-cover-blocking`).

It exists so the model lives at a low tier, separate from the live client
that produces it. A renderer or analyzer consumes the model without depending
on `erly-cover-blocking` (tier 7) and dragging its dist / RPC / anchor
stack into a caller that only reads on-disk `.coverdata` or renders a
snapshot it was handed. This is the same "factor the shared shape so each
piece stays focused" move as the `-sync` / `-salsa` adapter crates.

## Scope

Pure data types: structs and enums, public fields, no logic. The crate has
no functions; it is the vocabulary the live capturer fills and the
renderers / analyzers read.

`erly-cover-blocking` **re-exports every type defined here** (`pub use
erly_cover_types::{...}` in its `types` module), so its public surface is
unchanged by the relocation and existing callers that name
`erly_cover_blocking::CoverageSnapshot` continue to compile.

### Public surface

`CoverageSnapshot { modules, mode, path_used, at }`; `ModuleCoverage
{ module, file, functions }`, where the current live producers leave
`file: Option<String>` as `None`; `FunctionCoverage
{ function, arity, hit, call_count, clauses, line_coverage, branch_coverage }`.
`hit: Option<bool>` and `call_count: Option<u64>` are populated under native
`Function` / `FunctionCounters` mode and `None` on the form-patch path where
per-clause data is used instead. Native function-counter counts are the
OTP-reported values after `erl_bif_coverage.c` clamps them to `MAX_SMALL`.
`ClauseCoverage`; `LineCoverage`;
`BranchCoverage { node_line, label, branch_kind, generated, hit, call_count }`;
the `CoverageMode` and `CoverPath` enums; and a re-export of `BranchKind` /
`BranchLabel` from `erly-erl-rewrite` (the canonical home for branch-site
identity, not forked here).

`FunctionCoverage` and `BranchCoverage` both derive `Clone` (`BranchLabel`
and `BranchKind` are `Clone + Copy` in `erly-erl-rewrite`).

## Out of scope

### Out of domain

- **Session configuration** (`CoverConfig`, `AnchorPolicy`, `ModuleFilter`).
  Those are live-session construction concerns and stay in
  `erly-cover-blocking`. Only the *output* model lives here.
- **The on-disk `.coverdata` shape** (`CoverData`, `Bump`). That is
  `erly-cover`'s domain: a different representation of coverage (file
  bumps, with source paths) that renderers normalise alongside the snapshot.

### Deferred (speculative ergonomics)

- **Serialization.** No `serde` derive at v0.1. Speculative ergonomics
  per the scope-and-completeness framework: a serde feature on a pure
  data-model crate is sugar layered on an already-complete surface, not
  a domain-completeness gap. The current live producers and test
  callers work with the model in-process. An optional `serde` feature
  per ADR 0014 lands when a renderer or analyzer needs to persist or
  transmit the model across a process boundary.

## Definition of done for v0.1

- Re-exports: `Atom` (from `erly-symbols`).
- The snapshot model types compile with their fields and derives intact,
  moved verbatim from `erly-cover-blocking`.
- `erly-cover-blocking` re-exports them; its tests pass unchanged.
- The model is usable without the live client stack; renderer/analyzer crates
  are deferred callers and do not need to exist for v0.1 readiness.
- Layer 4 registered in `crates/xtask/src/main.rs`; `just preflight` green.

## Trust model / performance / runtime stance

Pure data types; no input is parsed and no work is done here. Sans-io, no
async, no salsa, no logging. Trust and performance are the consuming crates'
concerns.

## Test strategy

Smoke tests in `src/lib.rs` verify that new fields compile and are accessible
via `Debug` formatting. The types are exercised substantively by
`erly-cover-blocking` (which fills them). Renderer/analyzer crates are deferred
callers.

## Notes on design choices

- **Why a separate crate rather than folding into `erly-cover`.** The
  snapshot model needs `erly-erl-rewrite` (for `BranchLabel`), which would
  push `erly-cover` (a tier-3 on-disk format parser with many callers) up
  a tier and add an AST-rewriter dependency to a format crate. A focused
  types crate keeps `erly-cover` lean and gives the model a home that both
  the live capturer and the renderers can reach without a tier inversion.
- **Why not in `erly-cover-blocking`.** That is where it started; it was
  relocated precisely so renderers/analyzers do not inherit the live stack.
  The renderer crates' scope docs carry the resolved open question.
