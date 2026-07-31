# erly-spec-lower

- **Tier:** 4 (depends on `erly-spec`, `erly-types`, `erly-erl-ast`,
  `erly-symbols`)
- **Phase:** 10 (analysis tier)
- **Status:** ready (v0.1)
- **Depends on:** `erly-spec` (tier 3, `SpecDb` / `TypeDecl` /
  `FunctionType`), `erly-erl-ast` (tier 2, the `TypeExpr` grammar),
  `erly-types` (tier 2, the lattice + `TypeCtx`), `erly-symbols`
  (tier 1, identity).

## What this crate is

The semantic bridge from parsed Erlang type *syntax* to the type
*lattice*. `erly-spec` and `erly-erl-ast` give you the shape of a
`-spec` / `-type` / `-opaque` / `-callback` form (`TypeExpr`, `SpecDb`);
this crate lowers that shape into `erly-types` `Type` values in a
`TypeCtx`. It is the missing step between "I parsed the type forms" and
"I have lattice types I can subtype, intersect, and reason about."

It is a reusable substrate primitive (see
`docs/design/04-analysis-substrate.md`), not a one-caller helper. Known
callers: the `erly-types-stdlib` generator (lowers OTP stdlib specs to
build the signature corpus), the future signature-inference / IR layer
(lifts user-module `-spec`s as upper bounds), and any spec-aware tool (an
LSP hover that shows a function's declared type as a lattice value, a
lattice-based spec-diff). The lowering logic is ~1k-1.5k lines of real
work (a `TypeExpr` walker with type-variable scoping, `when`-constraint
binding, and user-type / opaque body registration); burying it inside a
build-time generator would force an extraction later when the inference
layer needs the same lowering. A focused crate avoids that.

The algorithm is borrowed from the sister analyzer's Erlang spec lifter
(per AGENTS.md) but adapted to consume erly's already-parsed
`erly-erl-ast::TypeExpr` rather than raw ETF terms, and to build
`erly-types` arena types.

## Scope

### Re-exports

```text
pub use erly_erl_ast::TypeExpr;
pub use erly_spec::SpecDb;
pub use erly_symbols::{Atom, FunctionRef, ModuleRef, TypeRef};
pub use erly_types::{ParamId, Type, TypeCtx};
```

`lower_type_expr` takes a `TypeExpr`, `lower_spec_db` a `SpecDb`,
`TypeParamScope::bind` an `Atom` and a `ParamId`, the module-qualified
entry points a `ModuleRef`, and the lowered tables are keyed by
`FunctionRef` / `TypeRef` with `Type` values. All are nameable from
this crate's root.

### Public API (shape; finalized at implementation)

```rust
/// A lowered `-spec`: one entry per `;`-separated clause, each an
/// argument list plus a return type, as lattice `Type`s. The structured
/// form (not a collapsed `function()` type) is what inference and the
/// stdlib generator both want.
pub struct LoweredSpec {
    pub clauses: Vec<LoweredClause>,
}
pub struct LoweredClause {
    pub args: Vec<Type>,
    pub ret: Type,
}

/// Lower a single type form into a lattice type, resolving type
/// variables through `scope` (LHS `-type` params and `when`-constraint
/// vars bind to `ParamId`s; unbound vars fall back to `any()`).
///
/// This bare entry has no enclosing-module context, so an unresolved
/// local user-type reference widens to `any()`.
pub fn lower_type_expr(ctx: &TypeCtx, expr: &TypeExpr, scope: &TypeParamScope) -> Type;

/// Lower a single type form against an enclosing module, keeping an
/// unresolved local user-type reference *nominal* (a `user_type` ref over
/// its `TypeRef`) rather than widening to `any()`. Use this when comparing
/// types nominally (e.g. signature diffing at a higher spec-diff layer,
/// where an opaque unknown must not be treated as the top type). No bodies are
/// registered, so the reference stays opaque. Distinct user-type names
/// stay distinct (incomparable); the same name stays reflexively equal.
pub fn lower_type_expr_in_module(
    ctx: &TypeCtx,
    expr: &TypeExpr,
    scope: &TypeParamScope,
    module: &ModuleRef,
) -> Type;

/// Lower a whole module's spec database: register every `-type` /
/// `-opaque` body into the ctx body table (so `user_type` / `opaque`
/// references resolve), then lower each `-spec` / `-callback` to a
/// `LoweredSpec`. Returns the per-`FunctionRef` lowered specs.
pub fn lower_spec_db(ctx: &TypeCtx, specs: &SpecDb) -> LoweredSpecs;

pub struct LoweredSpecs {
    pub specs: BTreeMap<FunctionRef, LoweredSpec>,
    pub callbacks: BTreeMap<FunctionRef, LoweredSpec>,
    /// The lowered local `-type` / `-opaque` bodies, in declaration
    /// order. `lower_spec_db` registers these into the ctx body table
    /// for resolution; it also surfaces them here so a caller that
    /// re-emits the lowered types into a *different* ctx (the stdlib
    /// corpus generator) can reconstruct the body registrations. Opaque
    /// bodies are flagged so the caller can honour D-OPAQUE-VIEW (emit
    /// opaque references nominally, without re-registering the body).
    pub type_bodies: Vec<LoweredTypeBody>,
}
pub struct LoweredTypeBody {
    pub type_ref: TypeRef,
    pub arity: usize,
    pub param_names: Vec<Atom>,   // original parameter names, Param(i) -> param_names[i]
    pub body: Type,
    pub opaque: bool,
}

pub struct TypeParamScope { /* small ordered Atom -> ParamId bindings */ }

impl TypeParamScope {
    pub fn bind(&mut self, name: &Atom) -> ParamId;
    pub fn lookup(&self, name: &Atom) -> Option<ParamId>;
}
```

The `type_bodies` field is an additive surface for re-emitting callers;
the lattice itself still resolves references through the ctx body table
that `lower_spec_db` populates as a side effect, so callers that lower
and use types in the *same* ctx ignore it.

### Type-form coverage

The full Erlang type grammar `erly-erl-ast::TypeExpr` exposes, lowered
faithfully: builtins (`any`/`none`/`term`/`atom`/`integer` and the number
tower/`boolean`/`pid`/`port`/`reference`), lists (`list`/`nonempty_list`/
`nil`/`string`/improper lists), tuples (`tuple/0` any and fixed-arity),
maps (required/optional entries, `map/0`), records (lowered to the
any-arity `tuple()` approximation at v0.1; see Out of scope), functions (`fun/0`, fixed
`fun((A) -> B)`, `bounded_fun` with `when`), unions, integer ranges,
binary `<<_:B,_:_*U>>` shapes, literals (atom / integer, unary `-`),
annotated types (annotation discarded), type variables (`ParamId` or
`any()`), and user / remote types (registered or referenced via
`TypeRef`).

### Body resolution

`-type Foo(A) :: ...` registers `Foo`'s body (parameterised by `A`'s
`ParamId`) into the `TypeCtx` body table via `define_body`; `-opaque` via
`define_opaque_body`. A `user_type` / `remote_type` reference lowers to
the lattice's `user_type` / `opaque` over a `erly_symbols::TypeRef`,
which the lattice resolves against the registered body (with the
D-OPAQUE-VIEW rule). Recursive types terminate via the lattice's expand
limits.

### Predefined-builtin markers

OTP's `erlang.erl` (preloaded) declares every predefined builtin type as a
self-referential documentation stub: `-type atom() :: atom().`,
`-type tuple() :: tuple().`, etc. These are NOT real redefinitions. A
declaration whose name/arity is a recognized builtin AND whose body is a
bare self-reference to that same name is treated as a *marker*: it is
excluded from local shadowing and not registered as a body, so references
resolve to the lattice builtin (`atom()` -> `ctx.atom_any()`), not to a
self-referential `user_type(erlang:atom/0)`. A genuine redefinition (a
builtin name with a *non*-self-ref body) still shadows the builtin per
OTP-26+ semantics. `record/0` (the OTP-29 native-records predefined
type) is recognised and lowered to the `tuple()` approximation: every
record value is a tagged tuple, so `tuple()` is a sound supertype that
participates correctly in subtyping. A dedicated record lattice variant
is out of scope. A dedicated record lattice variant is speculative
ergonomics: no caller needs to distinguish a record from an arbitrary
tagged tuple at the lattice level yet.

### `when`-constraints and parametric polymorphism

A `when V :: B` constraint's bound `B` is substituted into the signature,
so the constrained structure survives, EXCEPT when `B` is the top type
(`term()` / `any()`): then `V` is a genuine universally-quantified type
variable and stays a free `Param` rather than collapsing to `any()`. This
preserves the declared polymorphism of OTP's higher-order specs:
`lists:map(Fun, List1) -> List2 when Fun :: fun((A) -> B), List1 :: [A],
List2 :: [B], A :: term(), B :: term()` lowers to `(fun((A) -> B), [A]) ->
[B]` with `A`, `B` as free `Param`s linking the positions, not the lossy
`(fun((any()) -> any()), [any()]) -> [any()]`. Free element variables that
appear only inside a bound (`T` in `A :: [T]`) likewise stay `Param`s.
Constraint-free polymorphic specs like `-spec id(X) -> X.` are also
handled: the args / return walk binds any free variable into the scope
as a fresh `Param`, so the linkage survives just like a
`when`-constrained spec.

## Out of scope

### Out of domain

- **Parsing.** `erly-erl-ast` / `erly-spec` already turn ETF / forms
  into `TypeExpr` / `SpecDb`; this crate starts from those.
- **The lattice algebra.** `erly-types` owns construction and
  operations; this crate only calls the constructors.
- **Inference.** Deriving a signature from a function *body* is the
  inference layer's job. This crate lowers *declared* types (`-spec` /
  `-type`), not inferred ones.
- **The stdlib corpus + its generator.** `erly-types-stdlib` owns the
  OTP signature corpus and the `gen-types-stdlib` xtask; it *uses* this
  crate's lowering.
- **Elixir / Gleam-specific parsing.** Elixir compiles `@spec`/`@type`
  to Erlang absform; this crate lowers that shared shape.
  Language-specific parsing (`erly-elixir-spec`) is a sibling crate's
  concern.

### Deferred (with engineering reason)

- **Precise tagged-tuple record lowering.** `record/1` lowers to
  `tuple()` (any-arity tuple) rather than the concrete tagged tuple
  `{RecordName, Field1, ..., FieldN}`. The engineering blocker: a
  record's field *list* (declaration order + arity) lives in the
  `-record` attribute (`Form::Record`), not in the type form, and
  `erly-spec`'s `SpecDb` carries no record table: there is nothing to
  thread the ordered fields from. Emitting a fixed tuple from the field
  *overrides* alone would place fields at hash-random positions (a
  soundness hazard the sister analyzer guards against by widening to
  `any()` when the table is absent); `tuple()` is the sound
  approximation (a concrete tagged tuple is a subtype of it). Unblocks
  when `erly-spec` exposes a record table (a `BTreeMap<TypeRef,
  Vec<Atom>>` field-order map) that the lowering entry points accept, at
  which point `record/1` can lower to the precise tagged tuple with
  overrides applied by position and unoverridden fields defaulting to
  `any()`.

### Deferred (speculative ergonomics)

- **Elixir/Gleam-specific lowering nuances.** The Erlang absform path
  covers Elixir specs structurally (shared grammar). Elixir struct types,
  protocol types, and Gleam HM-imported types *may* need dedicated
  handling, but no concrete caller has surfaced a type shape that the
  shared absform path lowers incorrectly. Erlang is the canonical
  reference (AGENTS.md); asymmetric depth is by design. Waits for a
  caller that hits a real lowering gap.

## Definition of done for v0.1

- `lower_type_expr` covers every `TypeExpr` variant `erly-erl-ast`
  produces, verified against real parsed specs (not assumed), with
  unbound/forward-compat shapes falling back to `any()` rather than
  panicking.
- `lower_spec_db` registers type/opaque bodies and lowers specs/callbacks
  to `LoweredSpec`s; recursive and mutually-recursive types terminate.
- Type variables and `when` constraints bind to `ParamId`s correctly and
  round-trip through the lattice's `substitute_params`.
- Tests over real committed fixtures (lower the specs of a real `.beam`'s
  Dbgi and assert the resulting lattice types via subtyping; see
  `tests/realfixture.rs`, which drives the OTP `gen_server.beam` end to
  end). Scope doc matches the shipped API; layer registered at tier 4;
  `just preflight` green.

## Why no differential oracle (ADR 0008 N/A)

This crate touches no OTP wire format or protocol: it lowers an
already-parsed AST (`erly-erl-ast`, itself oracle-validated against the
OTP compiler's absform) into our own lattice. The OTP-format boundary is
upstream. Correctness is against the lowering contract: for known type
forms, assert the produced lattice type by subtyping / emptiness against
hand-constructed expected types, over real `.beam`-sourced specs. This is
the same posture as a view crate over already-validated input (ADR 0010
in spirit), not an oracle gap.

## Trust model / performance / runtime stance

Pure, sans-io, no async, no salsa, no logging. Consumes typed AST + builds
lattice types in a caller-supplied `TypeCtx`. Cold path relative to the
inference inner loop (a spec is lowered once, then the lattice does the
hot work). Clauses without concrete `when` bounds finish after lowering;
they do not traverse the resulting BDDs for a no-op parameter substitution.
Type-parameter scopes retain cheap clones of the AST's `Atom` names in a
small ordered vector, avoiding hash-table setup and owned string keys for
the typical one-to-four-parameter signature.
Local declaration resolution indexes `(name, arity)` within the enclosing
module and borrows the AST call's atom for lookup; it constructs an owned
`TypeRef` only when the resulting nominal lattice node needs one. The
`type_reference_heavy` benchmark exercises module-aware builtin lowering,
where shadow detection must remain allocation-free. "Don't be embarrassing"
budget; no benchmark gate at v0.1.
`panic!` only on invariant violations, never on a malformed type form
(forward-compat shapes lower to `any()`).

## Test strategy

- **Real-fixture lowering** (`tests/realfixture.rs`): lower the
  `-spec`s extracted from a committed `.beam`'s Dbgi (reuses the
  `gen_server.beam` fixture committed under `erly-behaviours`) and
  assert the lattice types by subtyping (e.g.
  `gen_server:reqids_size/1` returns `non_neg_integer()`,
  `reply/2` returns the singleton atom `ok`).
- **Per-form unit tests** (`src/lower.rs`): each
  `TypeExpr` variant lowers to the expected lattice shape (unions,
  ranges, maps required/optional, records lowering to `tuple()`,
  funs, bounded funs with constraints, user/remote types, type
  vars, empty union / `none()`, `any()`). Property coverage compares
  borrowed local declaration lookup with canonical full-`TypeRef`
  membership across Erlang, Elixir, and Gleam module identities.
- **Body resolution** (`src/spec_db.rs`, 20 tests): `SpecDb`
  construction from hand-built `Form` values; spec/type/callback
  insertion; forward-ref resolution; recursive type registration
  without diverging; opaque-vs-transparent distinction inside vs
  outside the defining module.
- **Scope lookup** (`src/scope.rs`, 2 tests): registered vs
  unregistered type lookup.
- **Fallback:** an unrecognised / forward-compat form lowers to
  `any()`, not a panic.
- **Benchmark:** `benches/type_reference_heavy.rs` lowers 1,024 local
  builtin references under a segmented module identity, pinning the
  allocation-sensitive shadow-lookup path.

## Open questions

- **Record lowering target.** *Settled at implementation.* `erly-spec`'s
  `SpecDb` exposes no record table and `TypeExpr::Record` carries only the
  record name plus per-field overrides (not the ordered field list, which
  lives in `Form::Record`). With no field order threadable, the precise
  tagged-tuple lowering is not expressible without a soundness hazard, so
  `record/1` lowers to `tuple()` (any-arity tuple) at v0.1. See the
  "Precise tagged-tuple record lowering" Deferred entry above for the
  engineering trigger that unblocks the precise form.
