# rizer-spec-diff

Status: ready
Release: v0.1
Layer: 4 (see xtask layer map; depends on `rizer-symbols`,
`rizer-erl-ast`, `rizer-spec`, `rizer-types`, and
`rizer-spec-lower`)

## What this crate is

A signature-level diff over two `SpecDb` values (one per side
of a hypothetical upgrade), classifying each public function's
declared signature change into a small enum of categories:
unchanged, parameter-narrowed, parameter-widened,
return-narrowed, return-widened, removed, added, and
ambiguously-changed. Output is a `SpecDiff` value enumerating
these per-function classifications, plus parallel `TypeDiff`
and `CallbackDiff` values for the analogous type-alias and
callback signatures.

This is the third HCR-safety primitive after `rizer-spec`
(phase 6 item 1-2) and `rizer-beam-diff` (phase 6 item 3-4).
The forcing function is `rizer-hcr-safety` (phase 7), which
combines a `ModuleDiff` (from rizer-beam-diff) with a `SpecDiff`
(from this crate) under a safety policy. `rizer-spec-diff`
answers "what, at the signature surface, changed?"; the policy
above decides whether the change is upgrade-safe.

Reference: `lib/dialyzer/src/erl_types.erl` for OTP's own
subtyping predicates, and `lib/stdlib/src/erl_pp.erl` for the
canonical type-expression rendering this crate's reports lean on.
The narrow / widen / ambiguous classification rests on the
`rizer-types` set-theoretic lattice (lowered via
`rizer-spec-lower`), not a hand-rolled predicate.

Nothing in this crate is wire-format; ADR 0008's differential-
oracle discipline does not apply (the upstream `rizer-spec`
oracle covers the absform-decode side). Correctness lives in
the classification predicate -- that is unit-tested with curated
input pairs, plus property-test invariants
(reflexivity / inversion).

## Scope

A single crate exposing per-axis diff types and one entry
point that walks two `SpecDb` inputs once and emits the
combined diff. Identity types live in `rizer-symbols`; this
crate does not define a parallel `FunctionRef` or `TypeRef`.

### Entry point

```text
pub fn diff_specs(left: &SpecDb, right: &SpecDb) -> SpecDiff;
```

Total over both inputs. Walks each axis once. No errors: if
both `SpecDb` inputs are well-formed (which they are by the
construction contract on `rizer-spec`), the diff itself cannot
fail.

### Output

```text
pub struct SpecDiff {
    pub module: ModuleRefDiff,        // home-module identity
    pub functions: BTreeMap<FunctionRef, FunctionSpecDiff>,
    pub types: BTreeMap<TypeRef, TypeDeclDiff>,
    pub callbacks: BTreeMap<FunctionRef, CallbackDiff>,
    pub optional_callbacks: OptionalCallbacksDiff,
    pub exported_types: ExportedTypesDiff,
}

// Distinct from rizer-beam-diff::ModuleDiff (which carries the broader
// per-axis structural diff). Named ModuleRefDiff to make the collision
// non-issue at use sites consuming both crates.
pub enum ModuleRefDiff {
    Same(ModuleRef),
    Changed { left: ModuleRef, right: ModuleRef },
}

pub enum FunctionSpecDiff {
    Unchanged,
    ParameterNarrowed,
    ParameterWidened,
    ReturnNarrowed,
    ReturnWidened,
    BothNarrowed,
    BothWidened,
    Mixed,           // some narrowed, some widened
    Ambiguous,       // lattice could not order the types
    Added(Spec),
    Removed(Spec),
    Changed { left: Spec, right: Spec },  // structural change
                                          // not classifiable by
                                          // narrow / widen
}

pub enum TypeDeclDiff {
    Unchanged,
    KindChanged { left: TypeDeclKind, right: TypeDeclKind },
    BodyChanged { left: TypeDecl, right: TypeDecl },
    Added(TypeDecl),
    Removed(TypeDecl),
}

pub enum CallbackDiff {
    Unchanged,
    Added(Callback),
    Removed(Callback),
    SignatureChanged { left: Callback, right: Callback },
}

pub struct OptionalCallbacksDiff {
    pub added: BTreeSet<FunctionRef>,
    pub removed: BTreeSet<FunctionRef>,
}

pub struct ExportedTypesDiff {
    pub added: BTreeSet<TypeRef>,
    pub removed: BTreeSet<TypeRef>,
}
```

`BTreeMap` / `BTreeSet` for deterministic iteration.

### Subtyping predicate

The narrow / widen / ambiguous classification rests on the
set-theoretic lattice from `rizer-types`, lowered via
`rizer-spec-lower::lower_type_expr_in_module`. One `TypeCtx` is
created per `diff_specs` call and reused across all clause
comparisons (append-only; all `Type` indices remain valid). Each
side is lowered under its own home module (`SpecDb::module`) so an
unresolved local user-type reference stays *nominal* (a
`user_type` ref over its `TypeRef`) instead of widening to
`any()` -- widening an opaque unknown to the top type would
fabricate narrow/wide verdicts (`my_type()` is not a supertype of
`integer()`). For each clause-pair a shared `TypeParamScope` is
built by collecting all type-variable names from both sides' args
and result; this ensures a variable `A` on the left lowers to the
same `Param(id)` as `A` on the right, so reflexive specs compare
as `Same`.

The lattice handles, without any hard-coded rules:

- Reflexivity, top (`any()`), bottom (`none()`).
- The full numeric tower (`pos_integer() <: non_neg_integer() <:
  integer()`, precise integer ranges, integer literals).
- Binary / bitstring hierarchy (`binary() <: bitstring()`).
- Atom literals vs `atom()`.
- List covariance (proper / nonempty, element-wise).
- Tuple element-wise subtyping (same arity).
- Function contravariance (fixed-arity funs; fixed fun `<:`
  `function_any()`).
- Arbitrary unions and intersections (BDD-canonicalised,
  order-independent).
- Map required / optional / rest structure.
- User-type and opaque references compared nominally (without
  alias body registration -- see below).

`Ambiguous` is now reserved for genuinely undecidable cases:
incomparable types with no set-theoretic ordering, uninstantiated
type variables (a `Param(id)` and a concrete type are incomparable
without a call-site substitution), and recursive user-types
(nominal comparison only).

The predicate does **not** register alias bodies. Two specs
referencing `my_type/0` compare nominally as `user_type(TypeRef)`
on both sides -- same `TypeRef` gives reflexive subtyping; different
`TypeRef` gives incomparable. If `my_type` was redefined to a
different body, that surfaces in `TypeDeclDiff`, not in
`FunctionSpecDiff`. A consumer that wants alias-unfolding diffing
combines this crate's output with the type-decl diff itself.

Constraints (`when` bounds) are not applied in the lowering pass.
Type variables lower via the shared scope only (name-consistent
params). This matches the former simple predicate's
constraint-ignoring behavior -- no regression -- while deciding
strictly more pairs than the simple predicate could. Constraint-
aware lowering is a future refinement (see Open questions).

### `FunctionSpecDiff` classification rules

For functions present on both sides:
- Run the subtyping predicate on each parameter pair (left
  param `i` vs right param `i`) and on the result.
- Each comparison yields one of:
  - `Same`: left == right (structurally equal)
  - `Narrower`: right <: left, but not vice versa
  - `Wider`: left <: right, but not vice versa
  - `Incomparable`: neither direction holds
- Aggregate the per-position results into the `FunctionSpecDiff`
  variant per the matrix below:

| params                       | result    | classification            |
| ---------------------------- | --------- | ------------------------- |
| all Same                     | Same      | `Unchanged`               |
| all Same                     | Narrower  | `ReturnNarrowed`          |
| all Same                     | Wider     | `ReturnWidened`           |
| all Narrower (none Wider)    | Same      | `ParameterNarrowed`       |
| all Wider (none Narrower)    | Same      | `ParameterWidened`        |
| all Narrower (none Wider)    | Narrower  | `BothNarrowed`            |
| all Wider (none Narrower)    | Wider     | `BothWidened`             |
| mix of Narrower / Wider on params | --   | `Mixed`                   |
| any Incomparable             | --        | `Ambiguous`               |
| arity differs                | --        | `Changed { left, right }` |

A multi-clause spec compares clause-set against clause-set.
v0.1 simplification: if both sides have the same number of
clauses in the same order, classify clause-wise and aggregate
per the most-pessimistic rule (one `Ambiguous` -> overall
`Ambiguous`). Mismatched clause counts -> `Changed`.

### Constraint handling: spec vs callback

The spec classification path (`classify_clause`) compares only
`args` and `result`, deliberately ignoring the `when` constraint
list. A constraint-only divergence in a function spec surfaces as
`Unchanged`. This is intentional: v0.1 does not have a separate
"constraint changed" verdict, and routing constraint noise through
the narrow / widen classification matrix would corrupt it.

The callback classification path (`classify_callback`) uses full
anno-ignoring structural equality (`function_type_eq`), which
includes constraints. A constraint-only change in a callback
therefore surfaces as `SignatureChanged`. This asymmetry is
deliberate: `CallbackDiff` has only a binary `Unchanged` /
`SignatureChanged` shape -- there is no richer classification to
corrupt -- and a constraint change is a real absform change.
Alpha-equivalence (constraint reorder, variable rename) is deferred
for both paths; see the Deferred section.

## Out of scope

### Out of domain

- **Type satisfaction at runtime.** "Does this `Term` satisfy
  this `TypeExpr`?" is not a diff question. `rizer-types`
  handles the lattice; runtime value checking is a separate
  concern.
- **Spec inference.** Given a function body, infer its spec.
  Different research problem; entire crates' worth of work.
- **Cross-module subtyping with alias resolution.** Following
  `module:type()` references across modules to compare two
  alias unfoldings is multi-module work; this crate stays
  single-module-per-side. A consumer with a multi-module index
  resolves remote types itself before calling `diff_specs`, or
  accepts the `Ambiguous` verdict.
- **Recursive-type subtyping.** `-type tree() :: leaf | {tree(),
  tree()}.` -- comparing two recursive types requires fixed-
  point analysis. The lattice compares the nominal `user_type`
  references without unfolding bodies; two recursive types
  with different names are incomparable (Ambiguous), two with
  the same name are reflexively equal (Same). Full structural
  comparison of recursive types is out of domain.
- **Opaque-type body change inside `FunctionSpecDiff`.**
  `-opaque token() :: integer().` on left, `-opaque token() ::
  binary().` on right. The function `-spec f() -> token().` is
  *unchanged* across the two versions, so `FunctionSpecDiff`
  correctly reports `Same` -- it compares specs nominally, by
  `TypeRef`, and the spec text did not move. The opaque body
  change is real, but it is already surfaced by `TypeDeclDiff`
  (the `-opaque` declaration's `BodyChanged` verdict). Surfacing
  it a second time inside `FunctionSpecDiff` would duplicate
  `TypeDeclDiff` and require piercing opacity in the spec diff,
  which is `TypeDeclDiff`'s responsibility by design. A consumer
  that wants "the function returns a type whose body changed"
  joins this crate's `FunctionSpecDiff` with its `TypeDeclDiff`
  on the shared `TypeRef`.
- **Bidirectional / refinement / dependent types.** Not in OTP's
  type system; not a diff question.
- **Salsa, async runtimes, logging.** Sans-io per ADR 0002.
- **Diff rendering / pretty-printing.** This crate produces
  values; rendering them as text is consumer concern. (The
  upstream `rizer-spec::print_spec` is reusable for the
  `left` / `right` fields when rendering is desired.)

### Deferred (with engineering reason)

- **`exported_types`-only mode.** Tool-builder test: a consumer
  cares only about externally-visible API surface (not internal
  specs). Engineering reason: a 3-line filter on the input,
  trivially added, but earns its place when a consumer asks
  for it. v0.1 diffs every spec in the input.
- **Diff minimisation.** Tool-builder test: when both sides
  rename a type variable (`A` -> `T`), v0.1 surfaces a
  structural change. Alpha-equivalence canonicalisation lifts
  later.
- **Per-position *type* detail in `ParameterNarrowed` and
  related variants.** Tool-builder test: an HCR consumer wants
  to know not just that *some* parameter narrowed, but *which*
  one and *to what type*. Engineering reason (a real blocker,
  not an API-shape stall): the lattice `Type` is an arena index
  valid only against the `TypeCtx` that minted it, and
  `diff_specs` creates that ctx internally and drops it at
  return -- so a `Type` cannot be carried out in a public
  variant; it would dangle. The bare position *index* is
  trivially exposable (the internal classification already
  walks per-position), but the useful which-type-narrowed-to-
  what payload requires first choosing an *escaped*
  representation that outlives the ctx: an owned `TypeExpr`
  echo, a rendered string (via `rizer-types`'s `render`), or a
  `PrimedType`-style serializable projection -- and `rizer-types`
  itself defers that owned/serializable projection (its own
  Deferred "serde on `Type` / `TypeCtx`" entry, ADR 0014). The
  blocker is that representation choice (and its upstream in
  `rizer-types`), not a missing consumer.
  The rizer-hcr-safety `SpecParameterNarrowed` finding documents
  this boundary explicitly.

## Definition of done for v0.1

- `diff_specs` implemented; total over the documented input
  shapes.
- Each `FunctionSpecDiff` / `TypeDeclDiff` / `CallbackDiff`
  variant has a unit test that triggers it on a constructed
  input.
- Lattice-backed subtyping predicate covered by a curated
  unit-test table (`subtype_table`): every previously
  hard-coded widening rule, plus lattice-precision cases that
  the former simple predicate returned Ambiguous for (union of
  ranges vs wider range, fixed fun vs function_any, atom-union
  reordering, nested tuple/list covariance, binary vs
  bitstring, type-variable reflexivity, Param vs concrete type).
  No rows flipped; lattice agrees with every expected value.
- Property tests:
  - **Reflexivity.** `diff_specs(db, db)` is `Unchanged` /
    empty for any `SpecDb`.
  - **Inversion.** `diff_specs(a, b).functions[f] == Narrower`
    iff `diff_specs(b, a).functions[f] == Wider`. (And the
    analogous flip for parameter / return / both axes.)
  - **Subtyping reflexivity.** Lattice `is_subtype(t, t)` for
    every constructible `TypeExpr t`.
- Real-fixture corpus: deferred. Diff classification is over
  `SpecDb` shapes, not over BEAM bytes; hand-constructed
  `SpecDb` values in unit tests + property-test invariants
  cover the same surface that a "realfixture" test would. The
  real-fixture leg lifts when path coupling to rizer-spec's
  test format is worth taking on (likely as part of a
  workspace-wide test-fixture-sharing crate, anticipated once
  enough crates participate).
- `BeamDiffError`-equivalent error type: not needed; this
  crate's entry point is total over `SpecDb` inputs (which are
  themselves `Result`-validated upstream).
- Layer 4 entry in `crates/xtask/src/main.rs::layer_map`. All
  five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are `SpecDb` values from `rizer-spec`; trust inherits.
No new trust boundary is crossed here. Output is total; no
panics on user input.

## Performance budget

- Workload: per-pair. Typical OTP module pair has tens to
  hundreds of public functions; the diff walks each at most
  once. The subtyping predicate is recursive over `TypeExpr`
  shape, bounded by the depth of the spec ASTs (typically
  dozens of nodes per spec).
- Budget: under 5 ms per typical pair; sub-50 ms on
  worst-case OTP-internals pairs.
- Benchmarks: not earned at v0.1. The crate is downstream of
  `rizer-spec`'s already-fast `from_forms`; consumers measure
  end-to-end.

## Test strategy

- **Unit tests.** Hand-construct `SpecDb` pairs that trigger
  each diff variant; assert exact classification. Curated
  table of subtyping pairs (left, right, expected verdict)
  covering each built-in rule.
- **Property tests.** Reflexivity (`diff_specs(db, db)` is
  empty); inversion (per-axis flip); subtyping reflexivity
  (`is_subtype(t, t)` always holds).
- **Real-fixture diff tests.** Deferred (see
  Definition of done). Hand-constructed `SpecDb` values in
  unit tests + property invariants cover the same surface for
  v0.1; the path coupling to rizer-spec's test-fixture format
  is not worth taking on without a workspace-wide
  test-fixture-sharing convention.
- **No fuzz target.** Input space is bounded by `rizer-spec`'s
  `SpecDb` shape, which already has fuzz coverage at its
  layer.

## Runtime stance

Sans-io per ADR 0002. Pure data + classification predicate.
`Send + Sync + 'static` at the public surface. Std-only plus
`rizer-symbols`, `rizer-erl-ast`, `rizer-spec`, `rizer-types`,
and `rizer-spec-lower`. No `unsafe`, no panics.

## Open questions

1. **Constraint-aware (`when`-bound) lowering.** The current
   pass lowers free type variables via a shared scope of name-
   consistent `Param`s. `when` constraint bounds (e.g. `A ::
   integer()`) are available in the `FunctionType` but not
   applied. A future refinement could substitute constraint
   bounds before calling the lattice, enabling verdict
   improvement on specs whose precision comes from constraints
   rather than from the declared argument types. This is the
   only remaining way to convert some `Ambiguous` verdicts to
   `Same` / `Narrower` / `Wider` without alias body
   registration.
2. **Type-alias unfolding.** The predicate does not unfold
   aliases before comparing function specs (nominal user-type
   comparison only). If a consumer wants "compare with alias
   resolution," that's a one-pass pre-processing step (register
   both sides' type-decl bodies in the `TypeCtx` before
   lowering). Lifts when forced.
3. **Multi-clause spec policy.** Requires same clause count in
   same order for a non-`Changed` verdict. A more sophisticated
   approach (clause-set unification) earns its place when a
   real upgrade pattern surfaces it.
4. **Public-API-only mode (export-filtered).** Filter the
   input `specs` map by membership in some external "exports"
   set. The crate diffs every spec; the filtering helper is a
   one-line wrapper but unconvincing without a consumer.
5. **Variance in clause-set comparison.** When clauses overlap
   non-trivially (e.g. left has clauses `[A; B]` and right has
   `[A; B; C]`), is the right side a widening (additional
   clause covers more) or ambiguous? Lifts when the simple
   "same clause count" rule proves too strict.
6. **Anno comparison.** Ignores `Anno` for diff purposes (a
   consumer cares about meaning, not source position). The
   `type_expr_eq` helper walks both sides excluding `anno`;
   the lattice lowering ignores anno entirely.

## Notes on design choices

Three load-bearing decisions:

- **`Ambiguous` escape hatch over false positives.** The lattice
  predicate is honest about its limits: returning
  `ParameterNarrowed` when we can't actually verify
  narrowing-vs-widening would be worse than `Ambiguous`.
  Consumers route ambiguous verdicts to a manual review pipeline.
  The predicate's contract is "yes / no / don't know" -- not
  "yes / no / guessed-yes." `Ambiguous` now appears less often
  (the lattice decides many cases the simple predicate could not),
  but it is still the correct answer for genuinely incomparable
  types (uninstantiated `Param` vs concrete type, different
  `user_type` references without bodies, recursive types).
- **Per-position aggregation drives the verdict, not whole-shape
  comparison.** The internal classification compares each
  parameter position independently and aggregates the results
  into the `FunctionSpecDiff` variant. The consumer-facing
  verdict is per-function, not per-position: `ParameterNarrowed`
  tells the consumer that some parameter narrowed but does not
  expose which position. Per-position consumer-facing data is
  deferred (see Deferred section). Whole-shape "left <: right"
  verdicts would collapse even the aggregated signal; the per-
  position internal classification preserves it up to the per-
  function boundary.
- **No alias resolution.** Types compare nominally at the
  surface level (one `Call { module, name, args }` node per
  reference; lowered to a `user_type(TypeRef)` atom in the
  lattice). This means consumers can clearly attribute a
  signature change to either "the spec body changed" or "the
  type alias `my_type/0` was redefined" by combining
  `FunctionSpecDiff` with `TypeDeclDiff`. Resolution is a
  composable wrapper (register alias bodies in the `TypeCtx`
  before lowering), not a built-in.
