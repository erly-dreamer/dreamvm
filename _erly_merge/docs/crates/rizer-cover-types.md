# rizer-cover-types

- **Tier:** 4
- **Phase:** 9 (coverage story)
- **Status:** ready (v0.1)
- **Depends on:** `rizer-symbols` (tier 1, `Atom`), `rizer-erl-rewrite`
  (tier 3, `BranchLabel` / `BranchKind` for branch sites).

## What this crate is

The shared coverage **data model**: `CoverageSnapshot` and its sub-types
(`ModuleCoverage`, `FunctionCoverage`, `ClauseCoverage`, `LineCoverage`,
`BranchCoverage`) plus the `CoverageMode` / `CoverPath` enums that a snapshot
carries. These are the typed output of a live coverage capture
(`rizer-cover-blocking`).

It exists so the model lives at a low tier, separate from the live client
that produces it. A renderer (`rizer-cover-report`) or analyzer
(`rizer-cover-analyze`) consumes the model without depending on
`rizer-cover-blocking` (tier 7) and dragging its dist / RPC / anchor stack into a
consumer that only reads on-disk `.coverdata` or renders a snapshot it was
handed. This is the same "factor the shared shape so each piece stays
focused" move as the `-sync` / `-salsa` adapter crates.

## Scope

Pure data types -- structs and enums, public fields, no logic. The crate has
no functions; it is the vocabulary the live capturer fills and the
renderers / analyzers read.

`rizer-cover-blocking` **re-exports every type defined here** (`pub use
rizer_cover_types::{...}` in its `types` module), so its public surface is
unchanged by the relocation and existing consumers that name
`rizer_cover_blocking::CoverageSnapshot` continue to compile.

### Public surface

`CoverageSnapshot { modules, mode, path_used, at }`; `ModuleCoverage
{ module, file, functions }` -- `file: Option<String>` carries the OTP source
path when the producer resolves it via `cover:is_compiled/1`; `FunctionCoverage
{ function, arity, hit, call_count, clauses, line_coverage, branch_coverage }`
-- `hit: Option<bool>` and `call_count: Option<u64>` are populated under native
`Function` / `FunctionCounters` mode and `None` on the form-patch path where
per-clause data is used instead; `ClauseCoverage`; `LineCoverage`;
`BranchCoverage { node_line, label, branch_kind, generated, hit, call_count }`;
the `CoverageMode` and `CoverPath` enums; and a re-export of `BranchKind` /
`BranchLabel` from `rizer-erl-rewrite` (the canonical home for branch-site
identity -- not forked here).

`FunctionCoverage` and `BranchCoverage` are deliberately not `Clone`
(`BranchLabel` is not `Clone`); consumers that need a copy reconstruct from
fields.

## Out of scope

- **Session configuration** (`CoverConfig`, `AnchorPolicy`, `ModuleFilter`).
  Those are live-session construction concerns and stay in
  `rizer-cover-blocking`. Only the *output* model lives here.
- **The on-disk `.coverdata` shape** (`CoverData`, `Bump`). That is
  `rizer-cover`'s domain -- a different representation of coverage (file
  bumps, with source paths) that renderers normalise alongside the snapshot.
- **Serialization.** No `serde` derive at v0.1; no consumer needs to
  serialize the snapshot model yet (the renderers consume it in-process).
  Add behind an optional feature per ADR 0014 when a consumer surfaces.

## Definition of done for v0.1

- The snapshot model types compile with their fields and derives intact,
  moved verbatim from `rizer-cover-blocking`.
- `rizer-cover-blocking` re-exports them; its tests pass unchanged.
- `rizer-cover-report` depends on this crate (not the live client) and its
  tests pass.
- Layer 4 registered in `crates/xtask/src/main.rs`; `just preflight` green.

## Trust model / performance / runtime stance

Pure data types; no input is parsed and no work is done here. Sans-io, no
async, no salsa, no logging. Trust and performance are the consuming crates'
concerns.

## Test strategy

Smoke tests in `src/lib.rs` verify that new fields compile and are accessible
via `Debug` formatting. The types are exercised substantively by
`rizer-cover-blocking` (which fills them) and `rizer-cover-report` (which reads
them).

## Notes on design choices

- **Why a separate crate rather than folding into `rizer-cover`.** The
  snapshot model needs `rizer-erl-rewrite` (for `BranchLabel`), which would
  push `rizer-cover` (a tier-3 on-disk format parser with many consumers) up
  a tier and add an AST-rewriter dependency to a format crate. A focused
  types crate keeps `rizer-cover` lean and gives the model a home that both
  the live capturer and the renderers can reach without a tier inversion.
- **Why not in `rizer-cover-blocking`.** That is where it started; it was
  relocated precisely so renderers/analyzers do not inherit the live stack.
  See `rizer-cover-report.md`'s resolved open question.
