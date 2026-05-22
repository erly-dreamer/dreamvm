# rizer-spec-diff

Status: ready
Release: v0.1
Layer: 4 (see xtask layer map; depends on `rizer-symbols`,
`rizer-erl-ast`, and `rizer-spec`)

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
subtyping predicates (the spiritual ancestor of the simple
predicate this crate ships at v0.1), and
`lib/stdlib/src/erl_pp.erl` for the
canonical type-expression rendering this crate's reports lean on.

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
    Ambiguous,       // simple predicate gave up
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

### Subtyping predicate (v0.1)

The narrow / widen / ambiguous classification rests on a
*simple* subtyping predicate. v0.1 ships with the following
rules (each a yes / no answer for "is left a subtype of right?"):

- **Reflexivity.** Structurally equal `TypeExpr`s: yes.
- **Built-in widening.** A handful of well-known supertype /
  subtype pairs hard-coded:
  - `non_neg_integer() <: integer()`
  - `pos_integer() <: non_neg_integer() <: integer()`
  - `binary() <: bitstring()`
  - `[T] <: list()`, `[] <: [T]`
  - `nil() <: list(T)`
  - `none() <: T` for any T (bottom)
  - `T <: any()` for any T (top)
- **Union widening.** `A | B <: C | D` if `A <: (C | D)` and
  `B <: (C | D)`. `A <: (B | C)` if `A <: B` or `A <: C`.
- **Tuple element-wise.** `{A1, ..., An} <: {B1, ..., Bn}` if
  every `Ai <: Bi` (same arity).
- **List element.** `[A] <: [B]` if `A <: B`.
- **Function contravariance.** `(A1, ...) -> R1 <: (B1, ...) -> R2`
  if every `Bi <: Ai` (contravariant) and `R1 <: R2` (covariant).
- **Atom-literal vs `atom()`.** `'ok' <: atom()`.
- **Integer-range narrowing.** `1..10 <: 0..20` if the inner
  range fits.

Anything outside these rules returns `Ambiguous` rather than a
guess. This is deliberate: the simple predicate is meant to
catch the obvious 80% of upgrade signature changes (return
broadened from `integer()` to `integer() | undefined`, parameter
narrowed from `term()` to `non_neg_integer()`); harder cases
(opaque-type unwrapping, recursive-type comparison, type-alias
resolution) are out of v0.1 scope and lift to `Ambiguous` until
a real consumer surfaces a need.

The predicate does **not** unfold type aliases. Two specs
referencing `my_type/0` compare structurally as
`{call, my_type, []}` on both sides; if `my_type` was redefined
to a different body, that surfaces in `TypeDeclDiff`, not in
`FunctionSpecDiff`. A consumer that wants alias-unfolding
diffing combines this crate's output with the type-decl diff
itself.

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
  (anticipated) would do that work.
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
  point analysis; out of v0.1 scope, surfaces as `Ambiguous`.
- **Bidirectional / refinement / dependent types.** Not in OTP's
  type system; not a diff question.
- **Salsa, async runtimes, logging.** Sans-io per ADR 0002.
- **Diff rendering / pretty-printing.** This crate produces
  values; rendering them as text is consumer concern. (The
  upstream `rizer-spec::print_spec` is reusable for the
  `left` / `right` fields when rendering is desired.)

### Deferred (with engineering reason)

- **Sophisticated subtyping (Dialyzer-class).** Tool-builder
  test: an HCR consumer wants the full Dialyzer subtyping
  predicate for fewer `Ambiguous` verdicts. Engineering reason:
  porting Dialyzer's lattice is substantial work; v0.1 ships
  the simple predicate and the `Ambiguous` escape hatch is the
  honest answer. `rizer-types` is now ready (the set-theoretic
  lattice exists), so the trigger is met; wiring it in to tighten
  the predicate is engineering-bounded and deferred (see
  `02-roadmap.md` for that crate's
  emergence).
- **Opaque-type semantic comparison.** Tool-builder test:
  `-opaque token() :: integer().` on left, `-opaque token() ::
  binary().` on right -- both opaque, so the body change is
  invisible to consumers but the diff should still surface it.
  Engineering reason: opaque-type policy is intertwined with
  the subtyping predicate; lifts with the Dialyzer-class
  upgrade.
- **`exported_types`-only mode.** Tool-builder test: a consumer
  cares only about externally-visible API surface (not internal
  specs). Engineering reason: a 3-line filter on the input,
  trivially added, but earns its place when a consumer asks
  for it. v0.1 diffs every spec in the input.
- **Diff minimisation.** Tool-builder test: when both sides
  rename a type variable (`A` -> `T`), v0.1 surfaces a
  structural change. Alpha-equivalence canonicalisation lifts
  later.
- **Per-position consumer-facing data in `ParameterNarrowed`
  and related variants.** Tool-builder test: an HCR consumer
  wants to know *which* parameter narrowed, not just that some
  parameter narrowed. Engineering reason: the internal
  classification already compares per-position; exposing the
  per-position vector in the variant requires a `rizer-types`
  typed-lattice representation to carry the position/type pair
  meaningfully. `rizer-types` is now **ready (v0.1)**, so the
  trigger is met; wiring its lattice types into the per-position
  data is engineering-bounded and deferred pending prioritization.
  The rizer-hcr-safety `SpecParameterNarrowed` finding documents
  this boundary explicitly.

## Definition of done for v0.1

- `diff_specs` implemented; total over the documented input
  shapes.
- Each `FunctionSpecDiff` / `TypeDeclDiff` / `CallbackDiff`
  variant has a unit test that triggers it on a constructed
  input.
- Subtyping predicate covered by a curated unit-test table:
  every built-in widening rule, every aggregation rule in the
  classification matrix, the `Ambiguous` escape hatch.
- Property tests:
  - **Reflexivity.** `diff_specs(db, db)` is `Unchanged` /
    empty for any `SpecDb`.
  - **Inversion.** `diff_specs(a, b).functions[f] == Narrower`
    iff `diff_specs(b, a).functions[f] == Wider`. (And the
    analogous flip for parameter / return / both axes.)
  - **Subtyping reflexivity.** `is_subtype(t, t)` for every
    constructible `TypeExpr t`.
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
`rizer-symbols`, `rizer-erl-ast`, `rizer-spec`. No `unsafe`,
no panics.

## Open questions

1. **Subtyping predicate scope.** v0.1 ships the simple rules
   above. The list earns extensions when curated test cases
   surface gaps the consumer notices. Track which rule was the
   last to land; revisit when a consumer reports an
   unhelpfully-`Ambiguous` verdict.
2. **Type-alias unfolding.** v0.1 does not unfold aliases
   before comparing function specs. If a consumer wants
   "compare with alias resolution," that's a one-pass pre-
   processing step (resolve `my_type/0` to its body in both
   sides). Lifts when forced.
3. **Multi-clause spec policy.** v0.1 requires same clause
   count in same order for a non-`Changed` verdict. A more
   sophisticated approach (clause-set unification) earns its
   place when a real upgrade pattern surfaces it.
4. **Public-API-only mode (export-filtered).** Filter the
   input `specs` map by membership in some external "exports"
   set. v0.1 diffs every spec; the filtering helper is a
   one-line wrapper but unconvincing without a consumer.
5. **Variance in clause-set comparison.** When clauses overlap
   non-trivially (e.g. left has clauses `[A; B]` and right has
   `[A; B; C]`), is the right side a widening (additional
   clause covers more) or ambiguous? Lifts when the simple
   "same clause count" rule proves too strict.
6. **Anno comparison.** v0.1 ignores `Anno` for diff purposes
   (a consumer cares about meaning, not source position).
   Verify by construction: every comparison goes through
   structural equality on `TypeExpr` body fields, which exclude
   anno through derive boundaries -- if rizer-erl-ast's
   `TypeExpr` derives include `Anno` in `PartialEq`, this
   crate has to walk and compare bodies manually. Resolve at
   skeleton time.

## Notes on design choices

Three load-bearing decisions:

- **`Ambiguous` escape hatch over false positives.** The simple
  predicate is meant to be honest about its limits. Returning
  `ParameterNarrowed` when we can't actually verify
  narrowing-vs-widening would be worse than `Ambiguous` --
  consumers can route ambiguous verdicts to a manual review
  pipeline. This is the predicate's contract: "yes / no /
  don't know," not "yes / no / guessed-yes."
- **Per-position aggregation drives the verdict, not whole-shape
  comparison.** The internal classification compares each
  parameter position independently and aggregates the results
  into the `FunctionSpecDiff` variant. The consumer-facing
  verdict is per-function, not per-position: `ParameterNarrowed`
  tells the consumer that some parameter narrowed but does not
  expose which position. Per-position consumer-facing data is
  deferred -- `rizer-types` now provides the typed-lattice support
  (trigger met), so this is engineering-bounded pending
  prioritization (see Deferred section). Whole-shape "left <: right" verdicts
  would collapse even the aggregated signal; the per-position
  internal classification preserves it up to the per-function
  boundary.
- **No alias resolution.** v0.1 keeps types structural at the
  surface level (one `Call { module, name, args }` node per
  reference). This means consumers can clearly attribute a
  signature change to either "the spec body changed" or "the
  type alias `my_type/0` was redefined" by combining
  `FunctionSpecDiff` with `TypeDeclDiff`. Resolution is a
  composable wrapper, not a built-in.
