# erly-types

- **Tier:** 2 (depends only on `erly-symbols`)
- **Phase:** 10 (analysis tier; the keystone)
- **Status:** ready (v0.1)
- **Depends on:** `erly-symbols` (tier 1: `Atom`, `ModuleRef`,
  `TypeRef`).

## What this crate is

The BEAM type lattice: a set-theoretic type representation and its
algebra. Types are sets of values; the operators are union (`|`),
intersection (`&`), and negation (`~`); subtyping is set inclusion
(`A <: B` iff `A & ~B` is empty). This is the Castagna / Duboc /
Petrucciani lineage of set-theoretic types -- the same family Elixir's
type system is built on -- encoded with binary decision diagrams (BDDs).

It is the keystone of erly's analysis substrate (see
`docs/design/04-analysis-substrate.md`): signature inference, dataflow,
and any type-aware tool (an LSP hover, a spec suggester, a doc generator,
a discrepancy analyzer) build on it. The algebra is ported from a prior-art Rust/BEAM analyser but
re-architected to be sans-io and salsa-free per ADR 0027.

## Design (ADR 0027)

A **self-contained BDD manager**:

- `Type` is a `Copy` newtype over a `u32` arena index. Equality is index
  comparison. No `'db` lifetime.
- `TypeCtx` owns the unique-table (hash-cons `BddNode -> Type`) and the
  computed-table (memoized apply results), both behind interior
  mutability, and is borrowed `&TypeCtx` through the recursive algebra.
  No global state; no thread-locals (the expand-limit guard and the
  opaque-body table live on the ctx).
- Identity from `erly-symbols` (ADR 0004): atoms are
  `erly_symbols::Atom`; type identity uses `TypeRef` / `ModuleRef`.
  No identity types defined here.
- Operations are free functions over the ctx; cross-call memoization is
  the ctx's computed-table, not salsa.

The BDD node is the classic three-form decision diagram: `True` (the
universe, `any()`), `False` (the empty set, `none()`), and `Branch {
atom, if_in, if_out }` deciding membership in a per-kind atom. Per-kind
emptiness (the satisfiability check at each `True` leaf path) covers all
the kinds below.

Context forks use persistent snapshot layers. Existing arena nodes,
hash-cons entries, computed results, and type bodies become immutable state
shared by the source and child without cloning their contents. Each context
then appends to independent local overlays, preserving the rule that types
minted after a fork are meaningful only in the context that minted them.

## Scope

### Type kinds

- **Atoms:** literal atoms (`erly_symbols::Atom`) and `atom()`; distinct
  literals are disjoint.
- **Integers:** ranges, including unbounded ends; intersection by
  straightforward range overlap (`max(low) .. min(high)`).
- **Floats.**
- **Bitstrings:** unit + base, gcd intersection.
- **Tuples:** fixed-arity component products (distinct arities disjoint)
  and the `tuple()` supremum.
- **Lists:** the empty list, `cons(head, tail)`, proper lists, and
  improper lists (`improper_list(head, tail)` and the `maybe_*` /
  `nonempty_maybe_*` families). The improper-list spine terminator can
  be any kind, so its emptiness is decided by unfolding and delegating
  to the list machinery rather than via the cross-kind partition.
- **Maps:** required and optional entries plus a rest pattern.
- **Functions:** domain -> codomain arrows; emptiness via Frisch's tally
  rule (contravariant domains).
- **Pids / ports / references.**
- **User types and opaques:** body resolution via the ctx's body table,
  with the D-OPAQUE-VIEW rule (a module sees its own opaques
  transparently; outside, they are nominal).

### Re-exports

```text
pub use erly_symbols::{Atom, ModuleRef, TypeRef};
```

`TypeCtx::atom_lit` takes an `Atom`, `define_body` a `TypeRef`, and
`substitute_in_module_opaques` a `ModuleRef`. A caller building types
needs no direct `erly-symbols` dependency to spell them.

### Public API (as shipped)

```rust
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)] pub struct Type(u32);

impl TypeCtx {
    pub fn new() -> Self;
    pub fn with_widening(widening: WideningParams) -> Self;
    pub fn widening(&self) -> WideningParams;

    // top / bottom
    pub fn any(&self) -> Type;
    pub fn none(&self) -> Type;

    // atoms
    pub fn atom_lit(&self, name: Atom) -> Type;
    pub fn atom_any(&self) -> Type;
    pub fn boolean(&self) -> Type;

    // numbers (with the OTP number-tower conveniences)
    pub fn int_range(&self, range: IntRange) -> Type;
    pub fn integer(&self) -> Type;
    pub fn non_neg_integer(&self) -> Type;
    pub fn pos_integer(&self) -> Type;
    pub fn float(&self) -> Type;
    pub fn number(&self) -> Type;

    // bitstrings (unit + base) and the binary/bitstring conveniences
    pub fn bitstring(&self, unit: u32, base: u32) -> Type;
    pub fn bitstring_any(&self) -> Type;
    pub fn binary(&self) -> Type;
    pub fn nonempty_binary(&self) -> Type;
    pub fn nonempty_bitstring(&self) -> Type;

    // tuples
    pub fn tuple(&self, elements: Vec<Type>) -> Type;
    pub fn tuple_any(&self) -> Type;

    // lists
    pub fn empty_list(&self) -> Type;     pub fn nil(&self) -> Type;
    pub fn cons(&self, head: Type, tail: Type) -> Type;
    pub fn proper_list(&self, element: Type) -> Type;
    pub fn nonempty_list(&self, element: Type) -> Type;
    pub fn improper_list_tail(&self, head: Type, term: Type) -> Type;
    pub fn improper_list(&self, head: Type, term: Type) -> Type;
    pub fn maybe_improper_list(&self, head: Type, term: Type) -> Type;
    pub fn nonempty_maybe_improper_list(&self, head: Type, term: Type) -> Type;

    // maps
    pub fn map_with_shape(&self, shape: MapShape) -> Type;
    pub fn map_any(&self) -> Type;

    // functions
    pub fn function(&self, domain: Vec<Type>, range: Type) -> Type;
    pub fn function_any(&self) -> Type;
    pub fn function_any_arity(&self, range: Type) -> Type;

    // pids / ports / references / type parameters
    pub fn pid(&self) -> Type; pub fn port(&self) -> Type; pub fn reference(&self) -> Type;
    pub fn param(&self, idx: u32) -> Type;

    // user types and opaques + their body table
    pub fn user_type(&self, r: TypeRef, args: Vec<Type>) -> Type;
    pub fn opaque(&self, r: TypeRef, args: Vec<Type>) -> Type;
    pub fn define_body(&self, r: &TypeRef, arity: usize, body: Type);
    pub fn define_opaque_body(&self, r: &TypeRef, arity: usize, body: Type);
    pub fn resolve_user_type_body(&self, r: &TypeRef, arity: usize) -> Option<Type>;

    // ctx forks (isolated type graph for a sub-computation)
    pub fn fork(&self) -> Self;
    pub fn fork_with_widening(&self, widening: WideningParams) -> Self;

    // ctx-level algebra conveniences (n-ary and slice/pair; delegate to `ops`)
    pub fn union(&self, types: Vec<Type>) -> Type;
    pub fn union2(&self, types: &[Type]) -> Type;
    pub fn union_slice(&self, types: &[Type]) -> Type;
    pub fn union_pair(&self, a: Type, b: Type) -> Type;
    pub fn intersection(&self, types: Vec<Type>) -> Type;
    pub fn intersection_slice(&self, types: &[Type]) -> Type;
    pub fn intersection_pair(&self, a: Type, b: Type) -> Type;
    pub fn negation(&self, ty: Type) -> Type;

    // round-trip to the surface `TypeKind` view
    pub fn kind(&self, t: Type) -> TypeKind;
    pub fn from_kind(&self, kind: TypeKind) -> Type;
}

pub mod ops {
    pub fn sup(ctx: &TypeCtx, a: Type, b: Type) -> Type;     // union
    pub fn inf(ctx: &TypeCtx, a: Type, b: Type) -> Type;     // intersection
    pub fn negate(ctx: &TypeCtx, t: Type) -> Type;
    pub fn is_empty(ctx: &TypeCtx, t: Type) -> bool;
    pub fn is_empty_in(ctx: &TypeCtx, t: Type, current_module: Option<&ModuleRef>) -> bool;
    pub fn is_subtype(ctx: &TypeCtx, a: Type, b: Type) -> bool;            // any-module view
    pub fn is_subtype_in(ctx: &TypeCtx, a: Type, b: Type, current_module: Option<&ModuleRef>) -> bool; // opaque view
    // BEAM arithmetic number-tower promotion (int/float -> number)
    pub fn arithmetic_promotion(ctx: &TypeCtx, lhs: Type, rhs: Type) -> Type;
    pub fn unary_arithmetic_promotion(ctx: &TypeCtx, operand: Type) -> Type;
}

/// Immutable arguments on `AtomKind::UserType` and `AtomKind::Opaque`.
/// Dereferences to `[Type]`; empty arguments allocate no backing storage,
/// while clones of non-empty arguments share their storage.
pub struct NamedTypeArgs(/* private */);

// Substitution -- re-exported at the crate root from bdd::substitute.

/// Substitute Param atoms in `t` per `subst`. Params absent from the map
/// are preserved. Use case: call-site instantiation of a parametric type
/// from a named-parameter map.
pub fn substitute_params(
    ctx: &TypeCtx,
    t: Type,
    subst: &HashMap<ParamId, Type>,
) -> Type;

/// Positional variant: maps Param(ParamId(i)) -> args[i].
/// Use case: call-site instantiation when the caller has an ordered
/// argument list rather than a named map (the common case for specs).
pub fn substitute_params_at_indices(ctx: &TypeCtx, body: Type, args: &[Type]) -> Type;

/// D-OPAQUE-VIEW expansion: replace every Opaque(M, _) whose module is
/// `current_module` with the resolved body from the ctx body table.
/// Out-of-module opaques pass through unchanged (the nominal view is
/// the only valid view from outside the defining module).
pub fn substitute_in_module_opaques(
    ctx: &TypeCtx,
    t: Type,
    current_module: &ModuleRef,
) -> Type;

// Pretty rendering, re-exported at the crate root from pretty.
pub fn render(ctx: &TypeCtx, t: Type) -> String;
```

The opaque view takes `Option<&ModuleRef>`: `Some(m)` sees module `m`'s
own opaques transparently (D-OPAQUE-VIEW), `None` is the fully-nominal
outside view. `pretty::render` (re-exported as `render`) reconstructs a
human-readable type from a BDD in lattice-canonical form (dialyzer-style
debug rendering); dialect-aware rendering targeting typespec-legal
syntax is `erly-dialect`'s job.

`AtomKind::ImproperList` carries an `ImproperListAtom` newtype (not a raw
`(Type, Type)` pair). `ImproperListAtom` has `pub fn head(&self) -> Type`
and `pub fn term(&self) -> Type` accessors; its constructor is
`pub(crate)`. External callers pattern-match on the variant and read
fields via the accessors; they cannot fabricate an `ImproperListAtom`
without going through `TypeCtx::improper_list_tail` or the higher-level
constructors. The newtype enforces a structural invariant the raw atom
shape cannot.

`AtomKind::UserType` and `AtomKind::Opaque` carry `NamedTypeArgs` rather than
an owned `Vec<Type>`. Pattern-matching callers retain normal slice ergonomics
through `Deref<Target = [Type]>`, `AsRef<[Type]>`, and iteration by reference.
`TypeCtx::user_type` and `TypeCtx::opaque` still accept `Vec<Type>`. Zero-arity
arguments use an allocation-free empty representation; non-empty arguments
become one immutable shared slice, so BDD-node and structural-view clones do
not allocate or copy argument handles.

### Widening

`WideningParams` (built directly or from a `WideningPreset`) is passed to
`TypeCtx::with_widening`. Two classes of knob:

- **Bounded-construction guards** the lattice enforces itself: the
  expand-depth and expand-node-count limits (the `BddOpScope` guard on
  the ctx) bound every BDD-constructing path (`sup` / `inf` / `negate`
  and the `is_subtype` / `is_empty` queries that build `A & ~B`), and the
  set-size / tuple-arity collapse fire during `union` / `intersection`
  construction so a growing type widens rather than exploding.
- **Solver convergence** (the fixpoint iteration limit) is the inference
  crate's concern, not the lattice's; the lattice provides the bounded
  algebra the solver iterates over.

## Out of scope

### Out of domain

- **Stdlib signatures.** The OTP / Elixir / Gleam standard-library type
  signatures live in `erly-types-stdlib` (layer 3), generated from real
  OTP. This crate is the algebra; it defines no library function types.
- **Type inference.** Deriving a function's signature from its body is
  the inference crate's job (`docs/design/04-analysis-substrate.md`).
  This crate provides the lattice the solver computes over.
- **Spec parsing.** Lifting `-spec` / Elixir `@spec` / Gleam signatures
  into lattice types belongs to the IR-lift layer, which calls these
  constructors. The lattice does not parse source.
- **Identity types.** `Atom` / `ModuleRef` / `TypeRef` live in
  `erly-symbols` (ADR 0004).

### Deferred (with engineering reason)

- **`serde` on `Type` / `TypeCtx`.** *Speculative ergonomics:* a `Type`
  is an arena index, meaningless without its ctx; serializing it is a
  snapshot-of-the-arena problem, not a derive. The right shape is a
  `PrimedType`-style serializable projection (per ADR 0014) that lifts a
  resolved type out of its arena. That projection earns its place when a
  persistent-cache caller (e.g. a primed-signature cache) anchors the
  serialized shape.
- **Finer map-shape subsumption in the emptiness walk.** When deciding
  whether a positive map line is cancelled by a negative one, the lattice
  only treats *identical* map shapes (same required / optional / rest) as
  subsuming. This is a sound under-approximation -- it never reports a
  non-empty line empty -- so correctness holds; it can just miss some
  provably-empty lines whose shapes differ structurally. *Precision
  refinement:* the conservative rule is sound and is the right v0.1
  shape. The precise rule (which needs the ctx and in-flight assumptions,
  both already threaded to the call site) lands when a real analysis
  loses precision on map negation in a way that affects a downstream
  result.
- **Differential against Elixir `Module.Types.Descr`.** A strong
  cross-implementation check, but `Descr` is not a stable public API and
  wiring it is its own infra task. The lattice laws (property tests) are
  the v0.1 correctness spine; this is a future hardening option.
- **Persistent / chained assumption-map sharing in
  `check_list_kind_with_improper`.** The current per-level
  `HashMap::clone()` is O(|assumptions|) per `expand_depth` step
  (default 8, balanced 32), so a deeply nested improper-list type with
  a large in-flight assumption set pays O(depth * |assumptions|) in
  clone overhead. `ExpandDepthGuard` bounds the depth factor, and the
  owned-map shape is the readable choice. *Performance refinement:* the
  persistent / chained assumption map (im-rc style or hand-rolled
  cons-list) is the principled replacement if a workload with a large
  in-flight assumption set makes the per-level clone dominate the
  emptiness check.

## Definition of done for v0.1

- All type kinds above construct, and `sup` / `inf` / `negate` /
  `is_empty` / `is_subtype` / `is_subtype_in` are implemented over them.
- The BDD manager (arena unique-table + computed-table, interior
  mutability, no salsa, no `'db`) is in place; `Type` is a `Copy` index.
- The view / pretty surface renders a BDD back to a readable
  (Erlang-canonical) type.
- The lattice-law property tests pass (see Test strategy) and the ported
  prior-art test corpus (algebra, substitution, merge, opaque-view,
  widening) passes.
- Scope doc matches the shipped API; layer registered at tier 2 in the
  xtask layer map; `just preflight` green.

## Why no differential oracle (ADR 0008 N/A)

ADR 0008 mandates a differential oracle for crates touching an **OTP
format or protocol**. A set-theoretic type lattice is neither: it is our
own analysis construct, and OTP provides no reference type-algebra to
differential against. The OTP-faithful obligation lands downstream, on
`erly-types-stdlib` (signatures generated from real OTP) -- not on the
algebra. Correctness here is against the **lattice laws**, property-
tested (below). This is the same posture as any pure-algebra crate; it is
not an oracle gap.

## Trust model

Pure in-process algebra over typed inputs constructed by the caller. No
untrusted bytes reach this crate (the format boundary upstream already
rejected malformed input). The bounded expand limits are correctness
guards against pathological BDD growth, not security limits (per the
resilience stewardship doc). `panic!` only on invariant violations
(e.g. a `Type` index out of the ctx's arena -- a construction bug);
never on input shape.

## Performance budget

Workload: the inner loop of signature inference -- millions of `sup` /
`inf` / `is_subtype` calls over a project's functions. This is a **hot
path**; it is the reason for the salsa-free arena design (ADR 0027).
Budget: index equality, Vec-backed arena, computed-table hits on
repeated apply pairs, no per-op allocation storms. Empty parameter
substitutions are identity operations and return the original `Type`
handle without walking or rebuilding its BDD. Non-empty substitutions
also retain the original interned handle for unaffected branches:
embedded type slices are traversed in order and copied only after the
first changed child. A changed map shape copies its other owned vectors
to build the new atom, but an entirely unchanged tuple, function, map,
user type, or opaque allocates no second replacement payload and does
not re-intern the branch. Criterion benchmarks for the BDD operations
(union / intersection / emptiness / substitution / populated-context
fork) are **required for
v0.1** here (not deferred per ADR 0015): this is the one crate whose
performance is a stated product driver, so it ships measured. Port
prior-art BDD bench as the starting point.

Named-type argument payloads are immutable and shared after construction.
This matters in recursive alias emptiness: each expansion reconstructs the
canonical assumption atom, and BDD traversal snapshots the same named atom.
Both operations retain the existing payload rather than allocating another
argument vector. Empty arguments remain allocation-free; this avoids
regressing the common zero-arity alias and opaque case.

Forking a populated context moves its current local stores into immutable
snapshot layers and shares those layers by `Rc`; it does not clone arena
nodes or hash-map entries. Repeated forks from an unchanged template only
clone the snapshot handles. A fork that grows adds nodes and map entries to
its own overlays, so divergent analysis work does not mutate the template or
sibling forks.

The emptiness walk keeps one mutable positive/negative constraint
line. Its explicit heap continuation stores the two pre-branch
lengths and the out-child handle; returning from the in-branch
truncates to those lengths and moves the branch atom from positive
to negative before visiting out. Traversal state is `O(BDD depth)`
and remains iterative for deeply nested diagrams, without cloning
both accumulated constraint vectors at every branch.

Each top-level union, intersection, or complement walk owns one
restriction scratch table for branch canonicalisation. The table is
cleared between distinct outer-atom constraints, so results cannot
leak across reductions, while its allocation is retained across every
`mk_branch` reached by that apply walk. Terminal children bypass the
table entirely. Standalone branch construction gets an operation-local
table with the same no-stale-cache boundary.

Same-kind intersections of two bare positive atoms can sometimes select
an existing operand exactly: `tuple() & {A, B}` is the concrete tuple,
and `function() & fun((A) -> B)` is the concrete function. The atom merge
returns a left/right selection to `bdd_and` in these cases, so the caller
reuses the already-validated operand handle instead of cloning the
compound atom payload and looking it up in the unique table again.
Independently resolved intersections still go through the ordinary
constructors. The selection seam cannot manufacture an unrelated
handle, and non-positive branch children bypass it.

Map-shape emptiness folds all positive shapes into one intersection. One
operation-local scratch object owns the required-key indexes, first-key order,
duplicate suppression, and optional-key indexes for that fold. Every
collection is cleared before the next pair, preventing required/optional
precedence or duplicate state from leaking, while retaining its allocation as
the accumulated shape grows. The output `MapShape` still owns fresh required
and optional vectors.

N-ary union and intersection consume their caller-owned input vector
and compact every balanced pair round into that same allocation. Pair
order, odd-tail carry, and the `O(log N)` tree are unchanged; the
vector's capacity is retained until the result is returned instead of
allocating a smaller vector for every round. Internal two-operand
constructors call a private pair seam, avoiding a transient
two-element vector while retaining the n-ary union entry point's
convergence-widening behavior.

Function-arrow emptiness uses the canonical Frisch subset rule, whose
worst-case time is exponential in the number of live positive arrows.
The existing 24-arrow cap remains the precision bound: above it the
check conservatively reports the line non-empty. At or below the cap,
subsets are walked incrementally rather than materialised:

- the positive-only phase visits every non-empty subset once, carries
  one component-wise domain intersection per selected-arrow depth, and
  prunes all supersets as soon as a domain becomes empty;
- the negative-witness phase carries the included-domain union and
  excluded-range intersection down one shared subset walk, eliminating
  failed negative candidates monotonically.

This keeps the canonical `O(2^n)` subset count. Each edge derives its
aggregate from its parent with one range or union operation and, in the
positive-only phase, one intersection per argument component; it does
not reconstruct an aggregate from all selected arrows. Working memory
is `O(n * arity + negatives)`, not `O(2^n)`: a 24-arrow check no longer
allocates two 16,777,216-entry `Type` tables before it can prune or
answer. That bound describes the subset traversal's own state; types
interned in the `TypeCtx` arena and its computed-table caches are
separate.

## Test strategy

- **Lattice-law property tests** (the spine, in place of an OTP oracle):
  `sup` / `inf` commutative, associative, idempotent; `A & any = A`;
  `A | none = A`; double negation; De Morgan; `A <: B` iff
  `is_empty(A & ~B)`; subtype reflexive and transitive; constructor
  round-trips through the view surface. Port from the prior-art
  `lattice_proptest.rs` / `algebra.rs`. Default case count is 4096
  (chosen as the highest count keeping the suite under ~5 s wall-clock;
  measured at ~3.5 s). The 64-case predecessor missed two ImproperList
  soundness bugs that only surfaced at 2000-10000 cases. Set
  `ERLY_TYPES_PROPTEST_CASES` to any u32 to override for deep-stress runs
  (e.g. `ERLY_TYPES_PROPTEST_CASES=20000`); `just preflight-matrix` runs
  the 20000-case override automatically as a periodic deep-stress stage,
  which the ADR-0008-N/A lattice earns in lieu of an OTP differential.
- **Per-kind unit tests:** integer-range gcd intersection, tuple
  arity-disjointness, cons / proper-list structure, map required /
  optional / rest, Frisch arrow emptiness, opaque D-OPAQUE-VIEW. Port
  prior-art `bdd_*.rs`, `opaque_view.rs`, `widening.rs`, `view.rs`,
  `pretty.rs`. Frisch's streaming subset walk is property-checked
  against the former table algorithm on small unary and binary domains;
  a 24-live-arrow disjoint-domain regression covers bounded-memory
  pruning at the cap. The general BDD path walk is property-checked
  against its former snapshot walker for exact path order, polarity,
  and short-circuiting over generated shared diagrams; a 20,000-deep
  regression keeps the continuation stack on the heap. Generated
  branch-reduction sequences compare the reused restriction scratch
  table with the former fresh-table lifecycle; capacity regressions
  cover allocation-free terminal children and allocation reuse across
  repeated non-terminal reductions. Generated n-ary inputs compare
  in-place balanced reduction with the former round-allocating
  algorithm for exact combine order and result; explicit
  empty/singleton/odd/even cases pin capacity retention, and private
  pair seams are checked against the n-ary entry points under default
  and limit-one widening. Compound-atom substitution is generated
  across tuple, cons, proper/improper list, map, function,
  any-arity-function, user-type, and opaque atoms and compared exactly
  with the former always-rebuilding walker; focused cases pin both
  unchanged interned identity and changed-child ordering.
- **Same-kind intersection reuse:** generated representative atom pairs
  compare both operand orders with the former clone-and-re-intern
  algorithm for exact canonical handles. Large tuple/function cases pin
  left/right identity, while a non-positive child regression proves the
  operand-selection seam stays behind the bare-positive guard.
- **Map-shape scratch reuse:** generated pairs with duplicate required and
  optional keys, rest entries, and empty required-value intersections compare
  exact output ordering and emptiness with the former fresh-table merge. A
  second generated pair immediately reuses the populated scratch; a focused
  capacity regression proves every collection is cleared without releasing
  its allocation.
- **Named-type argument sharing:** zero-arity storage is asserted empty
  without an `Arc`; clones at arities 1, 2, and 128 are asserted to retain
  the same backing allocation. Generated arities through 64 compare the exact
  canonical `UserType` and `Opaque` handles produced by the public
  `Vec`-accepting constructor and an independently converted shared payload,
  proving content identity does not depend on the `Arc` allocation.
  Integration tests cover non-recursive and recursive parameterized aliases
  plus opaque inside and outside module views.
- **Benchmarks:** `benches/bdd.rs` (see Performance budget), including
  sparse substitution through a realistic named-type-heavy body where
  one parameter changes and the remaining compound atoms do not, plus a
  cold 128-element concrete-tuple intersection with `tuple()` and a
  24-shape map intersection that exercises repeated map-index folding, plus a
  32-argument recursive named-type emptiness check.
- **Fuzz:** N/A -- no parser; constructors take typed inputs.

## Runtime stance

Sans-io, no async, no salsa, no logging (foundation crates return data;
ADR 0002 / 0003). Single-ctx, single-thread-friendly (interior
mutability is not `Sync`; a `Send + Sync` ctx is a future concern only if
a parallel solver demands it, and is the solver's design problem).

## Resolved decisions

These were open during design and are settled as shipped in v0.1.

- **`TypeCtx` interior-mutability cell choice.** Resolved to `RefCell`
  / `Cell` (single-thread, `!Sync`); the recursive algebra threads
  `&TypeCtx` through. A `Sync` variant remains a future concern only if
  a parallel-fanout solver materialises, and is that solver's design
  problem (see Runtime stance).
- **Ctx-id safety on `Type`.** Resolved to document the invariant and
  skip the tagging cost: a `Type` index is only meaningful against the
  `TypeCtx` that minted it; mixing indices across contexts is a
  construction bug, and neither release nor debug builds assert against
  it (out-of-bounds access panics on the arena lookup). A future
  revision may add ctx-id tagging if a caller surfaces the misuse
  class (`lib.rs` crate docs).
- **`WideningParams` ownership split.** Resolved: the five knobs
  (`set_size_limit`, `tuple_arity_widen`, `expand_depth`,
  `expand_limit`, `solver_iteration_limit`) live in one
  `WideningParams` struct in `widening.rs`, applied at ctx
  construction; caller-level convergence config layers on top in the
  eventual inference crate.
