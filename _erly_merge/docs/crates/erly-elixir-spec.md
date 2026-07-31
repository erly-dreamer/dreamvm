# erly-elixir-spec

Status: ready
Release: v0.1
Layer: 3 (depends on `erly-elixir-dbgi`, `erly-erl-ast`, and
`erly-spec` -- all same-layer-or-lower per ADR 0009; plus
`erly-symbols` for identity types)

## What this crate is

A typed view over an Elixir module's `@spec` / `@type` / `@typep` /
`@opaque` / `@callback` / `@macrocallback` declarations. It consumes
the raw `Term` spec/type/callback bodies that `erly-elixir-dbgi`
surfaces and produces a typed `erly_spec::SpecDb`.

**This crate is a thin adapter, not a grammar reimplementation.**
The decisive fact: Elixir compiles `@spec`/`@type`/`@callback` to the
*same Erlang abstract typespec forms* Erlang `-spec`/`-type`/`-callback`
produce (the Elixir compiler's `:elixir_erl` backend emits standard
`{attribute, Anno, spec|type|callback, ...}` forms). The Erlang
typespec grammar parser already exists and is differential-tested:
`erly-erl-ast` exposes `parse_function_type` / `parse_type_expr` /
`parse_type_constraint` (producing `FunctionType` / `TypeExpr` /
`TypeConstraint`), and `erly-spec` exposes the typed view types
(`SpecDb` / `Spec` / `TypeDecl` / `Callback`, all with public fields).
This crate reuses both: it parses `erly-elixir-dbgi`'s already-classified
`Spec` / `TypeDef` / `Callback` `Term` bodies through `erly-erl-ast`'s
parser and assembles a `erly_spec::SpecDb`. No typespec grammar is
reimplemented here.

This is deliberately *unlike* prior-art Elixir spec lifters (~1000 LOC
each) that are ~95% duplicated from their Erlang spec lifter -- two parsers
for one grammar. We build zero: the grammar parser is shared. This is a case
where erly's layering does strictly better than the prior art.

It is the Elixir counterpart of how `erly-spec` consumes `erly-erl-ast`,
and the real caller that justifies `erly-elixir-dbgi`'s raw-`Term`
spec/type/callback fields.

References:
- `erly-erl-ast::{parse_function_type, parse_type_expr,
  parse_type_constraint, FunctionType, TypeExpr, TypeConstraint}` --
  the reused grammar parser + types.
- `erly-spec::{SpecDb, Spec, TypeDecl, TypeDeclKind, Callback}` --
  the reused typed-view output (public fields, externally
  constructible).
- `erly-elixir-dbgi::{ElixirDbgi, Spec, TypeDef, Callback}` -- the
  input (raw `Term` bodies, already classified by kind).
- Prior-art Elixir spec lifter -- prior art: the techniques to borrow
  (two-pass `bounded_fun` constraint binding, type-parameter recording,
  the `remote_type` vs `user_type` shape distinction -- a documented
  prior-art bug source) and the pattern to reject (silent `any()`/`nil`
  substitution on unrecognised forms).

## Scope

### Crate-wide shape

```text
// One entry point. Lifts a parsed Elixir-Dbgi value into a typed
// erly-spec SpecDb, parsing each raw type-expression Term via
// erly-erl-ast.
pub fn parse(dbgi: &ElixirDbgi) -> Result<SpecDb, ElixirSpecError>;
```

`SpecDb` is `erly_spec::SpecDb`; its `specs` / `types` / `callbacks`
maps carry `erly_spec::{Spec, TypeDecl, Callback}` whose type bodies
are `erly_erl_ast::{FunctionType, TypeExpr}`. The module identity is
the Elixir module's `ModuleRef` (the compiler-mangled `Elixir.A.B.C`
atom, from `ElixirDbgi.module`).

### What the adapter actually does

For each `dbgi.specs` / `dbgi.types` / `dbgi.callbacks` entry:
- Parse the raw `Term` body via the matching `erly-erl-ast` entry
  (`parse_function_type` for spec/callback clauses,
  `parse_type_expr` for type declarations). `bounded_fun`
  constraints are handled inside `erly-erl-ast::parse_function_type`;
  this adapter delegates once per clause.
- Key it by `FunctionRef` / `TypeRef` against the Elixir `ModuleRef`.
- Map `dbgi`'s `TypeDef.visibility` (`Type`/`Typep`/`Opaque`) onto
  `TypeDeclKind` and the `SpecDb.exported_types` set (public `@type` /
  `@opaque`).
- Source `TypeDecl.params` from `dbgi`'s `TypeDef.vars` (the
  declaration-order `[Vars]` list from the absform `{Name, Body,
  [Vars]}`), preserving phantom params and annotation-LHS vars in
  declaration order -- no body-walk reconstruction.
- Carry `Callback.is_macro` (the `MACRO-` macrocallback distinction
  dbgi already surfaces).
- Populate `SpecDb.optional_callbacks` from `Callback.is_optional`,
  which dbgi sets via the `:optional_callbacks` attribute cross-ref.

### Error type

`ElixirSpecError` -- fail loud on shapes the reused parser rejects or
on Elixir-specific decode failures. Never substitute a fabricated type
(`any()` / `nil`) for an unrecognised form -- that is the
"infallible-by-design" brittleness the resilience discipline rejects. Variants:

```text
pub enum ElixirSpecError {
    /// A spec/type/callback body Term did not parse as a typespec form.
    /// Carries the erly-erl-ast parse error and a TermDescription.
    ParseFailed { kind: &'static str, source: erly_erl_ast::ParseError },
    /// A shape erly-erl-ast accepted but Elixir-specific assembly
    /// could not place (e.g. malformed module ref).
    UnexpectedShape { reason: &'static str, payload: TermDescription },
}
```

`TermDescription` is `erly_etf::TermDescription` (`pub use`). The crate
root likewise re-exports `erly_elixir_dbgi::ElixirDbgi` and
`erly_spec::SpecDb` -- `parse`'s argument and result -- and
`erly_erl_ast::ParseError`, the typed `#[source]` on `ParseFailed`.
That last one is aliased to `ErlAstParseError`, following
`erly-project-lock` and the release-artifact crates: a bare
`ParseError` at this root would read as "the Elixir spec failed to
parse", when what failed is the Erlang abstract format underneath it.

### Behavioural guarantees

1. **No grammar reimplementation.** All type-expression parsing routes
   through `erly-erl-ast`; a grammar feature the Erlang parser gains is
   gained here for free.
2. **Fail loud.** An unparseable or unexpected form surfaces a typed
   `ElixirSpecError`; no `any()`/`nil` fabrication.
3. **Output is `erly_spec::SpecDb`.** Erlang and Elixir typed specs
   share one representation; callers analysing both languages do not
   branch on source language at the type level.
4. **Macrocallback distinction preserved** via dbgi's `is_macro`.

## Out of scope

### Out of domain

- **Typespec grammar parsing.** Reused from `erly-erl-ast`; not
  reimplemented. A new local type-expression parser would be the exact
  duplication this crate exists to avoid.
- **Deep expression / pattern / guard typing.** A future
  `erly-elixir-expr` over dbgi's raw clause-body `Term`s; out of scope.
- **Source-text spec parsing.** Specs come from compiled Dbgi
  (Erlang absform), not `.ex` text. `erly-exdoc` surfaces `@spec`
  source text by span for doc tooling; that is a different tier.
- **Salsa, async, logging.** Sans-io per ADR 0002.

### Deferred (with engineering reason)

- **Elixir-flavored type shapes (the ~5%).** If real fixtures surface a
  type form Elixir emits that the Erlang parser does not handle as-is
  (candidates: struct types, `dynamic()` lowering), handle it here as a
  documented adapter delta with a test. None confirmed: the
  cross-language oracle (Elixir `@spec` vs equivalent Erlang `-spec`)
  validates that the grammar is fully shared across all tested forms.
  Recorded as a known possibility, not an open gap.

## Definition of done for v0.1

- `parse(&ElixirDbgi) -> Result<SpecDb, ElixirSpecError>` reusing
  `erly-erl-ast`'s parser and `erly-spec`'s `SpecDb` output type;
  `ElixirSpecError` with `TermDescription` diagnostics.
- Unit tests: per-kind parse (spec / type / typep / opaque / callback /
  macrocallback), bounded-fun constraints, the `remote_type` vs
  `user_type` shape distinction (pin it -- a documented prior-art bug),
  and per-error-variant negative tests (fail loud, no fabrication).
- Real-fixture tests against committed `.beam` from a hand-rolled `.ex`
  exercising every kind, regenerated via xtask against the
  `mise.toml`-pinned Elixir.
- **Differential oracle (ADR 0008): cross-language.** Compile an Elixir
  module and a semantically-equivalent Erlang module with the same
  specs; assert `erly-elixir-spec::parse` and `erly-spec::from_forms`
  yield identical `FunctionType` / `TypeExpr` for the corresponding
  declarations. This validates the adapter + the shared-grammar claim
  directly. (The grammar itself is already oracle-tested in `erly-spec`;
  this oracle proves Elixir's forms feed it correctly.)
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`.
- All five workspace gates green; `check-fixtures-compile` green;
  `check-roadmap-status` green.

## Trust model

Format-crate tier: inputs are user-supplied bytes from the user's own
toolchain (the Dbgi chunk). Decode errors surface as typed
`ElixirSpecError`. No DoS hardening beyond what the lower crates provide.

## Performance budget

- **Workload.** Per-module spec set. Linear in the number of
  declarations; each parse is the reused `erly-erl-ast` walk over a
  bounded type-expression Term. Spec, callback, and type-declaration
  terms remain borrowed throughout that walk; only leaf data retained
  by the typed `SpecDb` is copied.
- **Benchmarks.** Deferred per ADR 0015. Trigger: a workload parsing
  hundreds of modules' specs per second.

## Test strategy

- **Inline unit tests** (`src/adapter.rs`, 26 tests): per-kind unit
  tests (`parse_spec_simple`, `parse_type_public`, `parse_type_private`,
  `parse_type_opaque`, `parse_type_with_param`, bounded-fun, remote
  type, user type, callback, macrocallback, error paths) against
  hand-constructed `ElixirDbgi` values.
- **Cross-language differential oracle**
  (`tests/cross_language_oracle.rs`, 5 tests): ADR 0008 oracle asserting
  structural equality of Elixir `@spec` and equivalent Erlang `-spec`
  parses -- the strongest validation that the reuse premise holds.

## Runtime stance

`Send + Sync + 'static`; sans-io per ADR 0002.

## Open questions

1. **Output-type reuse vs a thin local wrapper.** *Decided:* reuse
   `erly_spec::SpecDb` directly (public fields, constructible), so
   Erlang and Elixir typed specs share one representation. No
   Elixir-specific information has surfaced that `SpecDb` cannot hold
   without distortion.
2. **`parse` signature: `&ElixirDbgi` or individual slices?**
   *Decided:* `parse(dbgi: &ElixirDbgi)`. The `ElixirDbgi` carries the
   module ref the `SpecDb` needs; the single-argument shape is the
   narrowest correct surface.

## Notes on design choices

- **Reuse, don't reimplement.** The whole crate exists because Elixir
  specs are Erlang absform; the grammar parser and the typed-view types
  already exist. Building a parallel parser would be the duplication
  the project's simplicity discipline forbids.
- **Fail loud.** Unlike "infallible by design" lifters that substitute
  `any()`/`nil`, this crate surfaces typed errors so callers decide
  recovery -- the toolbox resilience posture.
- **Cross-language differential is the right oracle.** It validates the
  reuse premise end-to-end rather than re-testing a grammar the lower
  crate already covers.
