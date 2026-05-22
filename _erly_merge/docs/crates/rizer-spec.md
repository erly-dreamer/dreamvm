# rizer-spec

Status: ready
Release: v0.1
Layer: 3 (see xtask layer map; depends on `rizer-symbols`,
`rizer-erl-ast`, and `rizer-etf` for wild-attribute payload
decoding)

## What this crate is

A view over Erlang `-spec`, `-type`, `-opaque`, `-nominal`,
`-callback`, `-export_type`, and `-optional_callbacks` forms,
plus a source-level pretty-printer. Input is a `Vec<Form>` from
`rizer-erl-ast`; output is a per-module spec database keyed on
`rizer-symbols` identities (function and type references). The
crate decides nothing about subtyping, type inhabitation, or
satisfaction; it surfaces the *shape* of declared specs and
types, normalised once so consumers do not redo the per-form
sifting work.

This is the first crate of phase 6 (HCR safety primitives). The
forcing function is `rizer-spec-diff` (phase 6 item 5), which
consumes a `SpecDb` from each side of an upgrade and classifies
each public function's signature change. `rizer-spec` is the
shape both sides agree on; the diff is what `rizer-spec-diff`
produces.

Reference: `lib/stdlib/src/erl_pp.erl` (the canonical source-level
pretty-printer for absform; `erl_pp:attribute/1` and
`erl_pp:type/1` are the relevant entry points), `lib/stdlib/src/
erl_parse.yrl` (the canonical grammar; `function_type`,
`top_type`, and `type` productions are the relevant rules), and
`erts/preloaded/src/erlang.erl` (every kind of spec / type /
callback shape is exercised by the OTP standard library itself).

Nothing in this crate is wire-format; ADR 0008's differential-
oracle discipline applies via a different channel -- round-trip
through OTP's `erl_pp` is the discipline (see Test strategy).

## Scope

A single crate exposing a `SpecDb` value, the per-form `Spec`,
`TypeDecl`, `Callback`, and `OptionalCallback` types, an
`export_types` set, and a pretty-printer that produces source-
level Erlang. Identity types live in `rizer-symbols`; this crate
does not define a parallel `FunctionRef` or `TypeRef`.

### Identity-types prerequisite

`rizer-symbols` does not currently have `FunctionRef` or
`TypeRef`. Both are identity types per ADR 0004 ("atom / module
/ pid / ref / term live once"); they earn their place in
`rizer-symbols` because two known consumers exist in this same
phase (`rizer-spec` here, `rizer-spec-diff` next). The
identity-types extension lands as a focused `rizer-symbols`
update **before** this crate's skeleton.

```text
pub struct FunctionRef { module: ModuleRef, name: Atom, arity: u8 }
pub struct TypeRef     { module: ModuleRef, name: Atom, arity: u8 }
```

`arity: u8` matches OTP's documented arity bound (255 max via
`erlang:fun_info/2`'s `arity` field). The two types are distinct
even though they look identical because functions and types
share neither namespace nor lookup semantics in OTP; collapsing
them into a single shared type would invite caller bugs.

### Entry points

```text
pub fn from_forms(module: ModuleRef, forms: &[Form])
    -> Result<SpecDb, SpecError>;

pub struct SpecDb {
    pub module: ModuleRef,
    pub specs: BTreeMap<FunctionRef, Spec>,
    pub types: BTreeMap<TypeRef, TypeDecl>,
    pub callbacks: BTreeMap<FunctionRef, Callback>,
    pub optional_callbacks: BTreeSet<FunctionRef>,
    pub exported_types: BTreeSet<TypeRef>,
}

pub fn ill_founded_types(db: &SpecDb) -> Vec<TypeRef>;
```

`ill_founded_types` reports local `-type` / `-opaque` / `-nominal`
declarations that have no finite inhabitant (ill-founded). See
"Ill-founded type detection" below for the algorithm and precision
rules.

`BTreeMap` / `BTreeSet` (not `HashMap` / `HashSet`) so iteration
order is deterministic; consumers diffing two `SpecDb`s benefit
from stable order, and the pretty-printer's output reproduces
source-order-after-normalisation rather than hash-bucket-order.

`from_forms` filters the input form list down to spec / type /
callback / export-type / optional-callbacks attributes and
ignores everything else (function definitions, includes,
records, behaviour declarations, ...). The crate is a *view*,
not a parser of the full module.

### Per-form types

```text
pub struct Spec {
    pub function: FunctionRef,
    pub clauses: Vec<FunctionType>,
    pub anno: Anno,
}

pub struct TypeDecl {
    pub kind: TypeDeclKind,         // Type | Opaque | Nominal
    pub type_ref: TypeRef,
    pub params: Vec<Atom>,          // type variables, in order
    pub body: TypeExpr,
    pub anno: Anno,
}

pub enum TypeDeclKind { Type, Opaque, Nominal }

pub struct Callback {
    pub function: FunctionRef,
    pub clauses: Vec<FunctionType>, // -callback may also have ;-separated clauses
    pub anno: Anno,
}
```

`FunctionType`, `TypeExpr`, `TypeConstraint`, and `Anno` come
from `rizer-erl-ast` (re-exported here for ergonomics). This
crate adds **no** parallel TypeExpr surface. The roadmap entry's
"parser and pretty-printer" framing was misleading on first
read: the *parser* is `rizer-erl-ast` (which already produces
`TypeExpr`); rizer-spec is the *view + pretty-printer*. This
scope doc is the place that distinction lands.

`Anno` is preserved on every entry so consumers (e.g. an LSP
diagnostic emitter) can report source positions back from the
spec database.

### Pretty-printer

```text
pub fn print_spec_db(db: &SpecDb) -> String;
pub fn print_spec(spec: &Spec) -> String;
pub fn print_type_decl(t: &TypeDecl) -> String;
pub fn print_callback(c: &Callback) -> String;
pub fn print_type_expr(t: &TypeExpr) -> String;
pub fn print_function_type(ft: &FunctionType) -> String;
```

Output is source-level Erlang. ASCII; no smart quotes, no
em-dashes. The shape matches `erl_pp:attribute/1` and
`erl_pp:type/1` closely enough that round-tripping a real OTP
module's specs through `rizer-spec` and re-parsing via OTP's
own `erl_parse` produces a structurally-equal `SpecDb`. Exact
byte equivalence with `erl_pp` is **not** the bar (whitespace,
column layout, line breaks vary); structural equivalence after
re-parse is.

The printer takes ownership of indentation (4 spaces per level),
line-wrapping (target column 80, soft), and atom-quoting (atoms
that need quoting per `erl_scan` get them; atoms that do not
stay bare).

### `SpecError`

```text
pub enum SpecError {
    UnsupportedFormVariant { kind: &'static str, anno: Box<Anno> },
    DuplicateSpec { function: FunctionRef, first: Box<Anno>, second: Box<Anno> },
    DuplicateType { type_ref: TypeRef, first: Box<Anno>, second: Box<Anno> },
    DuplicateCallback { function: FunctionRef, first: Box<Anno>, second: Box<Anno> },
    InvalidArity { actual: u32, anno: Box<Anno> },
    UnboundTypeVar { name: Atom, anno: Box<Anno> },
    OptionalCallbackNotDeclared { function: FunctionRef, anno: Box<Anno> },
}
```

`Anno` is heap-indirected (`Box<Anno>`) inside variants so
`Result<SpecDb, SpecError>` stays comfortably under `clippy::
result_large_err`'s default threshold. Anno is ~100 bytes
(carries optional column / end-location / file / text strings);
duplicate-class variants would push the error variant past
~280 bytes without indirection, larger than `SpecDb` itself.
Pattern-matching callers dereference transparently
(`anno.line`, `&**anno`).

`UnsupportedFormVariant` is the catch-all for forms whose shape
this crate does not yet understand (e.g. a future OTP attribute
extension); it is a `Result::Err`, not a panic, so consumers can
choose to skip-and-continue. `DuplicateSpec` / `DuplicateType` /
`DuplicateCallback` cover the OTP compiler's own duplicate-
attribute error class -- in normal compilation these never reach
us (the compiler would have rejected the source), but a
manually-constructed form list might violate the constraint, and
typed errors are better than panics.

`OptionalCallbackNotDeclared` covers `-optional_callbacks([f/1])`
listing a function that has no `-callback f/1.` declaration.

`UnboundTypeVar` is a soft-validation: if a type body references
a variable not in `params`, that's a malformed type declaration
even if the absform decoded cleanly. We surface it because
`rizer-spec-diff` cannot meaningfully diff malformed types. The
anonymous wildcard `_` is exempt: it is Erlang's "any unconstrained
value" placeholder (each occurrence independent), pervasive in OTP
stdlib parameterised types (`gb_trees:tree(_, _)`, `sets`, `dict`, ...),
and is never treated as unbound.

### Ill-founded type detection

`ill_founded_types(db: &SpecDb) -> Vec<TypeRef>` reports local type
declarations that have no finite inhabitant. The canonical cases are
direct self-reference (`-type t() :: t().`), mutual recursion with no
base case (`-type a() :: b(). -type b() :: a().`), and structural
recursion with no base case (`-type stream() :: {integer(), stream()}.`).
An explicit empty alias (`-type e() :: none().`) is also reported.

**Algorithm.** Least-fixpoint inhabitation over the type-declaration
graph. This is a **least**-fixpoint question ("does a finite inhabitant
exist?"), which is the opposite of the greatest-fixpoint question that
`rizer-types` answers. `rizer-types` conservatively answers "non-empty"
for `t() :: t()` (greatest-fixpoint / widening semantics); that is the
correct answer for subtyping and refinement but the wrong answer for
inhabitation. `ill_founded_types` does NOT use `rizer-types`.

Start every local type-ref as UNKNOWN. Each iteration marks a type
inhabited when its body is inhabited under current knowledge (using the
rules below). Repeat until stable. Any type still not inhabited is
ill-founded.

**Inhabitation rules (selected precision boundary):**

- `none()` / `no_return()` / `never` -> uninhabited.
- `Union{variants}` -> inhabited iff ANY variant is inhabited.
- `Tuple{elements}` -> inhabited iff ALL elements are inhabited.
- `[T]` (proper list) -> **always** inhabited: `[]` inhabits it even
  when `T` is ill-founded.
- `[T, ...]` (nonempty list) -> inhabited iff `T` is inhabited.
- Map with a required (`:=`) entry whose value type is uninhabited ->
  uninhabited (that key cannot be filled). Optional (`=>`) entries never
  block inhabitation; `#{}` inhabits any map with only optional entries.
- Local `Call{module: None, name, arity}` -> look up by `(name, arity)`
  in the current fixpoint state.
- Remote `Call{module: Some(_), ...}` or a name not declared locally ->
  conservatively inhabited (single-module analysis cannot inspect foreign
  bodies).
- `Var` (type parameter) -> inhabited (can be instantiated to any
  inhabited type). Parametric declarations are evaluated at the
  declaration level, not at a specific use site; `-type box(A) :: {A}.`
  is well-founded even though `box(none())` would be empty.

**Cycle-witness detail.** The witnessing cycle could be recovered by
tracing which types remained uninhabited at fixpoint and following their
reference edges. That enrichment is speculative future work; the current
surface returns the uninhabited `TypeRef`s only.

## Out of scope

### Out of domain

- **Subtyping or type-equivalence checks.** Whether
  `non_neg_integer() | undefined` is a subtype of `integer() |
  atom()` is a typing question, not a shape question.
  `rizer-spec-diff` does the structural diff over surface shape;
  `rizer-types` (now ready v0.1) does the lattice work.
- **Type inhabitation / satisfaction.** "Does this `Term`
  satisfy this `TypeExpr`?" is not in scope. Consumers that
  need it (e.g. a Dialyzer-equivalent at HCR time) build the
  inhabitation predicate on top of `rizer-spec` and
  `rizer-types`.
- **Use-site emptiness.** `ill_founded_types` flags ill-founded
  *declarations*. Whether a specific instantiation like `box(none())`
  is inhabited is a use-site question; that analysis requires
  cross-module type resolution and is not in scope here.
- **Spec inference.** Given a function body, infer its spec.
  Different research problem; entire crates' worth of work.
- **Cross-module name resolution.** A `module:type()` reference
  inside a `TypeExpr` stays a `TypeCall { module: Some(...) }`;
  this crate does not chase the link. A consumer with a
  multi-module index resolves remote types itself.
- **Source-text reconstruction with comments.** `rizer-erl-ast`
  works on absform, which has no comments. The pretty-printer
  cannot reconstruct comments; that's a different parser
  pipeline (epp_dodger or merl) and a different scope.
- **Salsa, async runtimes, logging.** Sans-io per ADR 0002. A
  `rizer-spec-salsa` adapter is a focused sibling crate that
  ships when its scope doc is nailed down.
- **Erlang AST mutation / spec rewriting.** This is a *view*,
  not a transform. Producing a modified `SpecDb` and turning
  it back into a `Vec<Form>` is a separate concern (form
  emission) that this crate does not own.

### Deferred (with engineering reason)

- **Behaviour-callback completeness check.** Tool-builder test:
  an HCR-safety analyzer wants to verify that an upgraded
  module still implements every callback its declared
  behaviours require. Engineering reason: requires
  cross-module resolution of behaviour declarations (the
  `-behaviour(gen_server)` directive) plus pulling in the
  behaviour module's `-callback` set. Multi-module work
  belongs in `rizer-spec-diff` or higher; this crate stays
  single-module.
- **OTP 28+ `nominal` types.** Tool-builder test: a recent
  OTP-shipped module declaring `-nominal foo()`. Engineering
  reason: `nominal` is OTP-28+ syntax (`erts/preloaded/src/
  erlang.erl::nominal/0` referenced from `compiler/src/
  erl_lint.erl`). Already covered: `TypeDeclKind::Nominal` is
  a v0.1 variant. **Not deferred -- in scope.**
- **Spec-from-Elixir test fixtures.** Tool-builder test: an
  Elixir module's compiled `.beam` carries `-spec` attributes
  (Elixir's `@spec` compiles to Erlang abstract format). A
  fixture from a real Elixir module would exercise the
  consumer's path. Engineering reason: Elixir compiler
  toolchain is `mise`-pinned but adds setup cost to the
  fixture-regeneration step. Lands alongside the next batch
  of cross-toolchain real fixtures.
- **Pretty-printer output stability across OTP versions.**
  `erl_pp`'s output has historically shifted (whitespace,
  parenthesisation rules, atom quoting). v0.1 mirrors OTP 28's
  shape; older OTP versions may produce slightly different
  text from the same `Spec`. Stability across the supported
  OTP range is a follow-on concern.

## Definition of done for v0.1

- `rizer-symbols` updated with `FunctionRef` and `TypeRef`
  (focused commit, lands first).
- `from_forms` implemented; total over the documented form
  variants (`-spec`, `-type`, `-opaque`, `-nominal`,
  `-callback`, `-optional_callbacks`, `-export_type`).
  Unsupported variants surface as `SpecError::
  UnsupportedFormVariant`.
- All `SpecError` variants reachable; each has a unit test that
  triggers it on a constructed input.
- Pretty-printer stability property test: `print_type_expr` on
  a generated `TypeExpr` produces identical output when called
  twice (idempotency). The full `print -> erl_parse -> from_forms`
  structural-equality pipeline requires invoking OTP's `erl_parse`
  at test time, which is deferred; the oracle integration test
  provides the OTP-side correctness check by comparing our
  extracted `SpecDb` shape against what OTP's compiler sees.
- Real-fixture corpus: at minimum every form kind exercised
  against curated extracts of `lib/stdlib/src/lists.erl` (every
  spec idiom in OTP), `lib/stdlib/src/gen_server.erl`
  (callbacks + optional callbacks), `erts/preloaded/src/
  erlang.erl` (nominals, big-integer ranges, function types).
  Curated single-module extracts -- not whole-module copies --
  because the probe escript runs `compile:file/2` on each input
  and whole modules carry includes / behaviour deps that would
  pollute the fixture surface. Fixtures live at
  `crates/rizer-spec/tests/fixtures/` and are committed (per
  ADR 0008's real-fixture-spine discipline).
- Unit tests for hand-constructed forms covering every
  `TypeDeclKind` variant and every `SpecError` variant.
- `ill_founded_types` implemented with least-fixpoint inhabitation
  over `SpecDb.types`. Unit tests covering: direct self-reference,
  mutual recursion, structural stream recursion, `none()` alias;
  and well-founded cases: tree with base case, proper list of
  ill-founded element (the `[]`-inhabits-`[T]` trap case), nonempty
  list of ill-founded element (IS flagged), parametric `box(A)`,
  remote type reference (conservatively inhabited), map with only
  optional entries referencing ill-founded type (inhabited), map
  with required entry whose value is ill-founded (uninhabited).
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`. All
  five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are `Vec<Form>` from `rizer-erl-ast`, which inherits its
trust model from the source of the absform (typically
`rizer-beam-format::DebugInfo` or a future `rizer-source`
parser). No new trust boundary is crossed here. Malformed forms
surface as `SpecError`, not panics.

## Performance budget

- Workload: per-module. A typical OTP module has tens to
  hundreds of forms; large modules (the OTP compiler, Mnesia)
  reach low thousands. `from_forms` walks the form list once and
  inserts into `BTreeMap`s; that's `O(n log n)` per module.
- Budget: under 1 ms per typical module on a warm cache. Pretty-
  printing a single `Spec` is microseconds; printing a full
  `SpecDb` is a hundred microseconds at the upper end.
- Benchmarks: not earned. The crate is not in any hot loop;
  consumers build a `SpecDb` once per module per analysis pass.
  If `rizer-spec-diff` or a future incremental analyzer surfaces
  a performance concern, reconsider.

## Test strategy

- **Unit tests.** Hand-construct `Form` values for each
  attribute kind; assert the produced `SpecDb` shape. Hand-
  construct malformed forms for each `SpecError` variant;
  assert the specific error fires. ASCII fixtures.
- **Real-fixture round-trip.** Pull `Vec<Form>` from a
  committed BEAM file (regenerated via `cargo xtask
  gen-spec-fixtures`), run `from_forms`, pretty-print, re-parse
  via OTP's `erl_parse` (round-trip oracle: print our text,
  feed to OTP, compare structurally). The oracle file format is
  the same as `rizer-erl-ast`'s -- a TOML index naming the
  fixture path, the OTP-toolchain version that generated it,
  and the expected structural digest of the `SpecDb`.
- **Property tests.** A small `proptest` generator over
  `TypeExpr` shapes; assert `print_type_expr -> erl_parse ->
  TypeExpr` is the identity. The generator avoids ill-founded
  recursive types by construction.
- **No fuzz target.** Input space is bounded by `rizer-erl-ast`'s
  `Form` shape, which already has fuzz coverage at its layer.
  Adding a fuzz target here would re-test the same surface.

## Runtime stance

Sans-io per ADR 0002. Pure data + parsers + a string-producing
pretty-printer. `Send + Sync + 'static` at the public surface.
Std-only plus `rizer-symbols` and `rizer-erl-ast`. No `unsafe`,
no panics on user input.

## Open questions

0. **Public `print_type_expr` / `print_function_type` in
   `rizer-erl-ast`.** rizer-erl-ast's typed printer for these
   sub-form shapes is currently private; rizer-spec reuses
   `print_form` via a synthetic-Form wrap-and-slice. This works
   and is test-covered, but couples rizer-spec to rizer-erl-ast's
   `print_form` output format. If a future consumer (rizer-spec-
   diff, rizer-types) wants direct access to those printers, the
   forcing-function trigger lands and the extraction earns its
   place. Until then, the synthetic-wrap approach is fine.
1. **`FunctionRef` and `TypeRef` arity width.** v0.1 uses `u8`
   per OTP's documented 255 max. If a consumer later wants to
   model the BIF arity space (some BIFs go higher in older OTP
   releases) the field widens. Revisit when forced.
2. **`-spec` vs `-spec_for_erlang`.** OTP-26+ added an internal
   spec-attribute variant for the compiler's own use. We do
   not surface it; if a real-world consumer encounters one,
   document the gap and decide whether to extend the
   `TypeDeclKind` enum.
3. **Constraint normalisation.** `-spec foo(X) -> X when X ::
   integer().` is equivalent to `-spec foo(integer()) ->
   integer().`. v0.1 preserves the source shape (the `when`
   clause survives in `FunctionType::constraints`); a
   normalising pass that inlines simple constraints lands when
   `rizer-spec-diff` finds the un-normalised shape painful.
4. **Pretty-printer output stability.** See Out of scope /
   Deferred. Track which OTP version's `erl_pp` output we
   match.
5. **Atom-quoting edge cases.** Atoms like `'1abc'` need
   quoting; atoms like `foo` do not. The exact rule (per
   `erl_scan`'s reserved-word list, plus the start-with-
   lowercase-letter rule) has corners (Unicode atoms, atoms
   with embedded `'`). v0.1 follows OTP 28's `erl_atom_to_string/1`
   internal behaviour; cross-version drift goes to Open Q4.
6. **Fixture regeneration toolchain.** The same `mise`-pinned
   OTP toolchain that backs `rizer-erl-ast`'s fixtures backs
   ours. A future `cargo xtask gen-spec-fixtures` lands as
   part of v0.1 implementation.

## Notes on design choices

Three load-bearing decisions:

- **View, not re-parser.** `rizer-erl-ast` already produces
  `TypeExpr` from absform; reproducing that work here would
  duplicate logic and create drift. The crate's value is the
  per-module *index* (lookup by `FunctionRef` / `TypeRef`)
  plus the pretty-printer. Diarizer's `spec_view` module ships
  a similar shape; rizer's design is independent but lands at
  a similar place because the OTP source forces it.
- **`BTreeMap` / `BTreeSet` for stable iteration.** A
  `SpecDb`'s consumers (`rizer-spec-diff` chief among them)
  benefit from deterministic order. The cost over `HashMap`
  is `O(log n)` lookup vs `O(1)` average; on the scales we
  hit (hundreds to low thousands of entries per module), the
  log-factor is invisible against the surrounding work.
- **`FunctionRef` and `TypeRef` in `rizer-symbols`, not
  here.** ADR 0004 is non-negotiable for identity types; with
  two known consumers in this same phase
  (`rizer-spec`, `rizer-spec-diff`), the time to extract is
  now, not later.

## Notes on shape

The structural-equivalence-after-re-parse property -- not
byte-for-byte equality with `erl_pp` -- is what makes the
pretty-printer testable across OTP versions. Whitespace,
parenthesisation, and column layout are this crate's choices;
the *meaning* of the printed source is the contract.

The `Spec` / `Callback` `clauses: Vec<FunctionType>` shape
preserves OTP's `;`-separated multi-clause specs (`-spec foo(X)
-> Y when X :: integer(), Y :: atom(); foo(X) -> Y when X ::
atom(), Y :: integer().`). The pretty-printer round-trips the
clause list with `;` separators in source order.
