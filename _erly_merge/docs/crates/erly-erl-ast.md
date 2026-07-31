# erly-erl-ast

Status: ready
Release: v0.1
Layer: 2 (see xtask layer map; depends on `erly-symbols`, `erly-etf`)

## What this crate is

The Erlang abstract format AST and parser. It takes a `Term`
holding a form list (the kind produced by the
`erl_abstract_code` Dbgi backend, surfaced by
`erly-beam-format` as `DebugInfo::Erlang { abstract_code,
compile_opts }`) and lifts it into a typed `Module` value
covering every form, expression, clause, pattern, guard, type,
and bitstring shape OTP 23+ can produce. Reference:
`~/github/erlang/otp/erts/doc/guides/absform.md` (canonical),
`lib/stdlib/src/erl_parse.yrl` (grammar), and
`lib/stdlib/src/erl_abstract_code.erl` (Dbgi backend).

This crate is the substrate for static analysis on Erlang
sources without re-parsing source files: spec extraction,
behaviour callback discovery, callgraph construction, HCR safety
analysis, and anything else that wants the post-preprocessor
shape of a module. Every caller that wants more than chunk-
level information out of a BEAM enters through this crate. It
sits at layer 2 alongside `erly-etf` and `erly-beam-format`
(per ADR 0009 same-layer DAGs are allowed; this crate consumes
`erly-etf` `Term`s but does *not* depend on `erly-beam-format`
-- callers do the chunk read first and hand the
`abstract_code` term to us). Per ADR 0002 it is sans-io.

## Scope

A `Module` value plus the `parse_forms` entry point. Surface
shaped to mirror `absform.md` so the mapping between OTP's term
representation and our typed AST is mechanical.

### Entry points

- `pub fn parse_forms(forms: Term) -> Result<Module, ParseError>`
  -- accepts the bare form-list `Term` (a `Term::List` of form
  tuples) as stored in the `Dbgi` chunk and surfaced by
  `erly-beam-format::DebugInfo::Erlang.abstract_code`. Takes
  ownership so the parser can move atoms and `Vec`s out of the
  input rather than cloning every leaf -- callers who want to
  keep the original term clone before calling.
  - **No `raw_abstract_v1` wrapper at this boundary.** The
    `Dbgi` chunk stores `{erl_abstract_code, {AbstrCode,
    CompilerOpts}}` and `erly-beam-format` already pulls
    `AbstrCode` out as a bare form list. The
    `{raw_abstract_v1, Forms}` tuple shape is what
    `beam_lib:chunks(File, [abstract_code])` emits for callers
    asking for the legacy `abstract_code` name (the wrapper
    came from the legacy `Abst` chunk shape; `beam_lib`
    re-adds it for compatibility even when the data came from
    `Dbgi`). It is not stored in the `Dbgi` payload, and
    callers reaching this crate via `erly-beam-format` do
    not see it.
- `pub fn parse_form(term: Term) -> Result<Form, ParseError>` --
  parses a single form term. Useful for tests, REPL-driven
  exploration, and callers that want to validate one form at
  a time without building a `Module`.
- `pub fn print_module(module: &Module) -> String` and
  `pub fn print_form(form: &Form) -> String` -- structural
  pretty-printers that emit syntactically-valid Erlang source
  for forms and expressions. Round-trip is structural, not
  textual: re-parsing the printed source through OTP's
  `erl_parse` yields a form list equivalent to ours under the
  equivalence relation defined in Definition of done. Whitespace
  and parenthesisation may differ.
- Borrowed sub-form printers (`print_type_attribute`,
  `print_spec_attribute`, `print_callback_attribute`,
  `print_type_expr`, and `print_function_type`) reuse the same
  rendering rules without requiring callers to construct owned
  synthetic forms.
- `pub fn for_equivalence(module: &Module) -> Module` --
  normalises a `Module` for structural-equivalence comparison:
  strips annotations from all forms and expressions, and
  canonicalises literal values. Used by the round-trip oracle
  and any caller that wants to compare two modules without
  caring about source-position metadata.
- `pub struct EndLocation { pub line: u32, pub column: Option<u32> }`
  -- the optional end-of-span coordinates carried by `Anno::end`
  (the `set_end_location/2` shape from OTP 28+). Re-exported
  from `anno` at the crate root alongside `Anno`.
- `pub enum AnnoError` -- the typed decode error for annotation
  terms (negative line, malformed property list). Re-exported at
  the crate root; also surfaces as the source of
  `ParseError::BadAnnotation`. Callers that need to
  distinguish bad-anno from other parse failures can match on
  it directly.

### Re-exports

The crate re-exports the foreign types its own surface hands back, so a
consumer parsing forms needs no direct dependency on `erly-etf` or
`erly-symbols` just to spell them:

```text
pub use erly_etf::{BigInt, EtfFloat, Term};
pub use erly_symbols::{Atom, AtomError};
```

`Term` is what `parse_forms` / `parse_form` take, `EtfFloat` is
`Expr::Float`'s payload, `BigInt` is `TypeExpr::BigInteger`'s, `Atom` is
every name in the tree, and `AtomError` is the source of
`ParseError::BadAtomInForm`. Canonical definitions stay in the defining
crates.

### Module shape

```text
Module {
    name: Atom,
    forms: Vec<Form>,
}
```

`Module::name` is the value of the `-module/1` attribute. The
attribute is mandatory in any compiled module; absence surfaces
as `ParseError::ModuleAttributeMissing`. `forms` retains every
form (including the `module` attribute) in source order so
callers that want the original sequence get it.

### Form variants

- `Module { name: Atom, anno: Anno }` - `-module(Mod).`
- `Export { entries: Vec<FunRef>, anno: Anno }` - `-export([f/0,
  ...]).`
- `Import { module: Atom, entries: Vec<FunRef>, anno: Anno }` -
  `-import(M, [...]).`
- `ImportRecord { module: Atom, entries: Vec<Atom>, anno: Anno }` -
  `-import_record(M, [R, ...]).` for OTP 29 native records.
- `ExportRecord { entries: Vec<Atom>, anno: Anno }` -
  `-export_record([R, ...]).` for OTP 29 native records.
- `File { path: String, line: i64, anno: Anno }` -
  `-file("path", Line).`
- `Behaviour { name: Atom, attribute_atom: Atom, anno: Anno }`
  - `-behaviour(M).` / `-behavior(M).` (OTP accepts both as
  separate attribute names; `attribute_atom` carries the
  spelling actually used so pretty-print round-trips, and
  callers that don't care can ignore it).
- `Compile { options: Term, anno: Anno }` - `-compile(Options).`.
  The wire form is `{attribute, ANNO, compile, Options}` where
  `Options` is one term that may be a list of options or a single
  option. We pass it through verbatim; callers walk the term
  shape directly.
- `Record { name: Atom, fields: Vec<RecordFieldDecl>, anno: Anno }`
  - `-record(name, {field [= default] [:: type], ...}).`
- `NativeRecord { name: Atom, fields: Vec<RecordFieldDecl>, anno:
  Anno }` - OTP 29 `-record #name{field [= default] [:: type],
  ...}.` The abstract tag is `native_record`; we keep a dedicated
  form so callers can distinguish native records from tuple
  records.
- `Type { kind: TypeKind, name: Atom, params: Vec<TypeVar>, body:
  TypeExpr, anno: Anno }` - `-type`, `-opaque`, and `-nominal`
  (OTP 28+) declarations, distinguished by `TypeKind`. The
  abstract format is identical across the three variants
  (`{attribute, Anno, type | opaque | nominal, {Name, Body, Args}}`);
  only the attribute atom differs.
- `Spec { target: SpecTarget, name: Atom, arity: u32, clauses:
  Vec<FunctionType>, anno: Anno }` -- `-spec` (function-local or
  `-spec M:F/A`) and `-callback`. `SpecTarget` carries `Local |
  Remote { module: Atom } | Callback`. `name` / `arity` ride at
  the form level rather than inside `SpecTarget` because every
  spec variant carries the same pair, and downstream callers
  iterating specs match-and-grab `(name, arity)` without a
  per-variant destructure.
- `Function { name: Atom, arity: u32, clauses: Vec<Clause>, anno:
  Anno }` -- a top-level function definition.
- `WildAttribute { name: Atom, value: Term, anno: Anno }` --
  any user-defined attribute `-attr(Term).`. The value is
  surfaced as a raw `Term` so callers can structurally match
  without us choosing a one-true-shape per attribute name.
- `Eof { anno: Anno }` -- emitted by `erl_parse` for a closed
  parse, but Dbgi-stored form lists never contain it. Surfaced
  for completeness so a `Form` round-tripped through `parse_form`
  is total over the absform vocabulary.

`erl_parse` can emit `{error, _}` and `{warning, _}` markers in
its parse output. Per `absform.md` they are not stored in Dbgi
form lists. We reject them with `ParseError::ParseMarkerInDbgi`
rather than silently dropping them; if a caller ever feeds us
a freshly-parsed form list they get a typed signal instead of a
mystery missing form.

### Expressions, patterns, clauses, guards

A single `Expr` enum covers the union of expression and pattern
positions, mirroring OTP. The grammar conflates them in a single
production (`expr_max` overlaps `pattern`); a static analyser
layer can refine to a strict pattern grammar if it cares.
Where the absform distinguishes by context (e.g., `match` is
legal in both pattern and expression positions; `bin_element`
size expressions allow guards-only shape), we surface the union
and document the contextual predicate; callers that need
strict checks layer their own predicate on top.

Variants, grouped by category. Tuple shape on the wire is the
absform shape per `absform.md`; the typed shape is this crate's:

- **Literals.** `Atom`, `Integer { value: i64 }` (with a
  `BigInteger { value: erly_etf::BigInt }` overflow form for
  values that exceed `i64`; we reuse `erly-etf::BigInt`
  because its construction cost was paid at ETF decode --
  callers that need arithmetic still convert at the
  boundary), `Float { value: erly_etf::EtfFloat }`, `Char {
  value: u32 }`, `String { value: Vec<u32> }`. Char and string
  elements are 32-bit codepoints because Erlang strings are
  integer lists at the AST -- a `String` literal in source is
  an integer-list shorthand, and `Vec<u32>` (rather than
  `Vec<char>`) preserves codepoints that Rust's `char` rejects
  (surrogates and `>0x10FFFF` values that the OTP scanner
  permits).
- **Variables.** `Var { name: Atom }`. `_` is `Var { name:
  underscore }`; the discard meaning is contextual. Atoms are
  used (not strings) so `erly-symbols` interning applies.
- **Construction.** `Tuple { elements }`, `Cons { head, tail }`,
  `Nil`, `Map { entries }`, `MapUpdate { base, entries }`,
  `Bin { elements }`, `BinElement { value, size, type_specs }`.
  Map entries are `MapAssoc { key, value }` (`=>`) or
  `MapExact { key, value }` (`:=`), since the wire tags differ
  and so do their patterns-vs-expression rules.
- **Records.** `Record { base: Option<Box<Expr>>, name: RecordName,
  fields: Vec<RecordFieldInit> }`, `RecordFieldAccess { base,
  name: RecordName, field }`, `RecordIndex { name, field }`.
  `RecordName` is local (`#r{}`), remote native-record
  (`#m:r{}`), or wildcard native-record (`#_{}`). `RecordIndex`
  remains local atom-only, matching OTP's `#r.field` index form.
  Field lookup is by `Atom`. Records are *not* desugared at parse time:
  Dbgi preserves the `record` form, and so do we. Spec-driven
  expansion lives in a downstream crate (`erly-spec` /
  caller choice).
- **Operators.** `BinOp { op: BinOpKind, left, right }`,
  `UnaryOp { op: UnaryOpKind, operand }`. `BinOpKind` covers
  every binary operator the grammar admits (arithmetic,
  comparison, list ops `++` / `--`, boolean, bit-ops `band` /
  `bor` / `bxor` / `bsl` / `bsr`, send `!`). `UnaryOpKind`
  covers `not`, `bnot`, `-`, `+`. Record selection (`#R.field`,
  `Expr#R.field`) is *not* a binop on the wire -- it has its
  own `record_field` / `record_index` tags and surfaces as the
  dedicated `RecordFieldAccess` and `RecordIndex` variants.
  Precedence is not stored; the AST is structural, not textual.
- **Calls.** `Call { callee: Box<Expr>, args: Vec<Expr> }`. A
  remote call carries a `Remote { module, function }` callee
  variant; otherwise the callee is whatever expression position
  produced it (atom for known locals, var for dynamic, tuple
  for `M:F` resolved via tuple match, etc.). We do not
  materialise BIF calls specially; callers classify by atom
  name as needed.
- **Anonymous funs.** `LocalFun { module: Option<Box<Expr>>,
  name: Box<Expr>, arity: Box<Expr> }` for `fun M:F/A` and
  `fun F/A`. Each position is an `Expr` because the absform
  grammar admits any expression -- most commonly `Expr::Atom`
  / `Expr::Integer` for constant fun refs, but `Expr::Var` for
  dynamic cases such as `fun Mod:handle_call/3` where `Mod` is
  a variable (real OTP stdlib code reaches this). `module` is
  `None` for the two-position `fun F/A` form; in that form OTP
  emits bare atoms/integers (not wrapped expression nodes) and
  the parser constructs `Expr::Atom` / `Expr::Integer` values
  directly.
  `LambdaFun { clauses: Vec<Clause> }` for
  `fun(...) -> ... end`, `NamedFun { name: Atom, clauses }`
  for `fun Name(...) -> ... end`.
- **Control flow.** `Case { subject, clauses }`, `If { clauses
  }`, `Receive { clauses, after_clause: Option<ReceiveAfter> }`,
  `Try { body, of_clauses, catch_clauses, after_body }`,
  `Catch { expr }`, `Block { body }`, `Maybe { body, else_clauses
  }`, `MaybeMatch { pattern, expr }` (the `?=` operator inside
  a `maybe` block; both `Maybe` and `MaybeMatch` landed in
  OTP 25 as opt-in feature, default-enabled in OTP 27).
- **Comprehensions.** `Lc { elements: Vec<Expr>, qualifiers }`,
  `Bc { element: Box<Expr>, qualifiers }`, `Mc { entries:
  Vec<MapEntry>, qualifiers }`. Multi-valued list / map
  comprehensions (OTP 29+) parse source shapes `[E1, E2 || ...]`
  and `#{K1 => V1, K2 => V2 || ...}`. They are a single-element
  `Vec` for OTP 28.x and earlier output and a multi-valued `Vec`
  for OTP 29+ inputs.
  `Qualifier` is `Generate { strict: bool, pattern, expr }`
  (`<-` and `<:-`; strict variants OTP 28+),
  `BinGenerate { strict: bool, pattern, expr }` (`<=` and
  `<:=`; strict variant OTP 28+),
  `MapGenerate { strict: bool, key_pattern, value_pattern, expr
  }` (`<-` over a `K := V` pattern; the non-strict map
  generator landed in OTP 26, the strict variant in OTP 28),
  `Zip { qualifiers }` (`&&`; OTP 28+), and `Filter { expr }`.
- **Pattern-only / hybrid.** `Match { pattern: Box<Expr>, expr:
  Box<Expr> }` for `Pattern = Expression`; pattern-position
  occurrences of literal-only constructions reuse the same
  variants.

A `Clause { patterns: Vec<Expr>, guards: Vec<Vec<Expr>>, body:
Vec<Expr> }` is the universal clause shape. Guards are
`Vec<Vec<Expr>>` to mirror OTP's "list of guard sequences,
separated by `;`, each a `,`-separated list of guard tests."
Empty outer `Vec` means no guard.

Bin elements carry `value: Box<Expr>`, `size: Option<Box<Expr>>`,
and `type_specs: Vec<BinTypeSpec>` where `BinTypeSpec` is one of
the absform shapes: an atom (`integer`, `binary`, ...), a
`{Unit, n}` shape, an endianness (`big`, `little`, `native`), or
a sign (`signed`, `unsigned`).

### Type expressions

A `TypeExpr` enum mirrors the absform `Type` grammar:

- `TypeVar { name: Atom }`, `TypeAtom { value: Atom }`,
  `TypeInteger { value: i64 }` (and a `TypeBigInteger` overflow
  form), `TypeRange { low, high }`, `TypeBinary { base_size,
  unit }`.
- `TypeUnion { variants }`, `TypeAnnotated { name: Atom, body }`
  for `Name :: Type`.
- `TypeTuple { elements }`, `TypeMap { entries: Vec<MapTypeEntry>
  }` (entries carry `Assoc` or `Exact`), `TypeRecord { name:
  TypeRecordName, field_overrides }`, `TypeList { element,
  list_kind }` where `list_kind` is `Proper` or `Nonempty`.
- `TypeCall { module: Option<Atom>, name: Atom, args }` -- the
  remote/local type call. Built-in names (`any`, `none`, `pid`,
  `term`, `maybe_improper_list`, ...) appear as `TypeCall` with
  `module: None` and the canonical built-in atom name plus the
  full argument list (so `maybe_improper_list(T, U)` keeps both
  arguments rather than collapsing into a `TypeList` variant
  that loses `U`). Callers match by atom name. An exhaustive
  `TypePredefined` enum is speculative ergonomics on this
  complete surface; see Open questions.
- `TypeFun { spec: FunctionTypeShape }` for `fun((...) -> R)`.

A `FunctionType` for `-spec` and `-callback` carries `args:
Vec<TypeExpr>`, `result: TypeExpr`, and `constraints:
Vec<TypeConstraint>` where each constraint is `is_subtype(Var,
Type)` or the OTP-26+ shorthand. Multiple `;`-separated clauses
yield a `Vec<FunctionType>` on the `Spec` form.

### Annotations (positions)

A single `Anno` type, opaque-ish, carrying:

- `line: u32` (always present; per `erl_anno`, line is
  `non_neg_integer()` and `0` denotes "no source position").
- `column: Option<u32>` (per `erl_anno`, column is
  `pos_integer()`; absent when the compiler did not retain it).
- `end: Option<EndLocation>` (the `set_end_location/2` shape
  introduced in OTP 28; `EndLocation { line: u32, column:
  Option<u32> }` is a public type exported at the crate root;
  absent for older compilers).
- `file: Option<Arc<str>>` -- when an inner form's annotation
  diverges from the enclosing module's `-file` (re-set by
  `-file` directives or `-include` boundaries).
- `generated: bool` -- compiler-generated forms.
- `record: bool` -- the `record` annotation Dialyzer leans on.
- `text: Option<Arc<str>>` -- the original token text when the
  source compiler preserved it.

Construction goes through `Anno::new(line)` plus chainable
setters for the optional fields. Decoding from the absform's
ANNO term handles the three shapes `erl_anno:from_term/1`
emits: a bare integer line, a `{Line, Column}` tuple, and a
property list keyed by atoms (`location`, `column`, `file`,
`generated`, `record`, `text`, `end_location`). The
`location` property's value is itself either a bare line or a
`{line, column}` tuple -- the property *tag* is `location`,
not `line`; callers reading the shape from the wire match
the tag, not the field name. Unknown property keys are dropped
with no error -- OTP's `erl_anno` itself ignores keys it does
not know. Negative line values surface as
`ParseError::BadAnnotation`; the pre-OTP-19 "negative-line
means generated" convention is outside our supported OTP 23+
range.

### `ParseError`

Typed errors covering every place a malformed form term reaches
us. The `TermDescription` type referenced below is a small
printable summary of a `Term`'s top-level shape (tag + arity for
tuples, length for lists, atom name for atoms, `binary(Nb)` for
binaries) so error messages do not embed an entire decoded term.

- `ExpectedTuple { got: TermDescription }` / `ExpectedAtom` /
  `ExpectedInteger` / `ExpectedFloat` / `ExpectedList` /
  `ExpectedString` -- shape mismatch at a specific term position.
- `ExpectedNonEmptyList { form: &'static str }` -- expected a
  non-empty list at this position; got `[]`.
- `WrongArity { expected: usize, got: usize, form: &'static str }`
  -- a tuple of the wrong size for the form it claims to be.
- `UnknownFormTag { tag: Atom }` -- a tagged tuple whose tag is
  not in our absform vocabulary.
- `UnknownExpressionTag { tag: Atom }` -- ditto for expression
  positions.
- `UnknownTypeTag { tag: Atom }` -- ditto for type expressions.
- `BadAnnotation { source: AnnoError }` -- the ANNO term failed
  to decode (negative line, malformed property list).
- `BadAtomInForm { source: erly_symbols::AtomError }` --
  embedded atom term failed `Atom::from_utf8` validation.
- `BadIntegerWidth { context: &'static str }` -- a value claiming
  to fit a narrower width didn't (arity overflow, line number out
  of range). The `context` string names where the conversion was
  attempted. The underlying `TryFromIntError` / `checked_*` `None`
  is not carried: some overflow paths originate from
  `checked_shl` / `checked_add` (no `TryFromIntError` exists to
  hold), and `std::num::TryFromIntError` has no public constructor
  for synthesising one on those paths.
- `IntegerOverflow { context: &'static str }` -- an integer
  computation in a type expression could not be represented: negating
  `i64::MIN`, or a `div`/`rem` by zero in a compile-time binary
  integer operation (`context` names which).
- `InvalidCodepoint { value: u32 }` -- an integer value in a
  string's codepoint list is not a valid Unicode scalar (e.g. a
  UTF-16 surrogate or a value above `0x10FFFF`). Erlang permits
  arbitrary non-negative integers in string literals; converting
  to a Rust `String` requires valid Unicode codepoints.
- `ModuleAttributeMissing` -- `-module/1` not present in the
  form list. v0.1 treats this as fatal.
- `DuplicateModuleAttribute` -- two `-module` attributes. OTP's
  compiler rejects this; so do we.
- `ParseMarkerInDbgi { kind: ParseMarker }` -- an `{error, _}`
  or `{warning, _}` form in the input. Dbgi never carries
  these; surface rather than drop.

No `panic!` on user input; no `unwrap` outside tests.

## Out of scope

### Out of domain

Permanent, principled scope cuts. These define what kind of crate
this is; a future release of this crate does not pick them up.

- **Source-level parsing.** This crate does not lex Erlang source
  text. The input is the post-`erl_parse` form list from Dbgi.
  Source-level parsing lives in `erly-source` (phase 8) where
  a tree-sitter / rowan substrate is appropriate.
- **Preprocessor handling.** `-include`, `-define`, `-ifdef`,
  parse transforms. These are resolved upstream of Dbgi by
  OTP's `epp`; the form list we receive is already
  post-preprocessor. Callers that need pre-preprocessor
  structure reach for `erly-source`, not this crate.
- **Record expansion.** Dbgi preserves `record` forms; expansion
  (field-offset resolution, `R#name.field` to tuple-index
  rewriting) is an analysis-layer concern. Callers apply the
  pass downstream, sourcing field offsets from the record
  declarations on the same `Module`. We surface the structural
  shape and the `RecordFieldAccess` / `RecordIndex` variants
  honestly.
- **Type inference / subtyping.** Type expressions are surfaced
  structurally; no resolution of remote type calls, no
  subtyping, no constraint solving. That is `erly-spec` (phase
  6) and `erly-types` (phase 10) territory.
- **Bytecode awareness.** This crate does not look at the `Code`
  chunk. Abstract format describes source-level shape; bytecode
  is a different chunk and a different crate's concern.
- **Core Erlang.** A different IR. A separate
  `erly-core-erlang` crate (phase 8) covers Core Erlang AST
  plus a lifter from this crate.
- **Round-trip to byte-identical source.** Per `absform.md`
  line 163, parenthesised patterns are not distinguishable in
  the form list; whitespace is not stored. A strict textual
  round-trip is impossible from Dbgi by construction. The
  pretty-printer's contract is structural round-trip through
  OTP's `erl_parse`, not textual identity.
- **`-file` directive expansion.** `Anno::file` carries the
  per-form file when present, but we do not synthesise a
  per-form file path by walking `File` forms. That is a
  caller-side concern; callers layer it on top.
- **Macros and compile-time evaluation.** `?MODULE`,
  `?FUNCTION_NAME`, etc. are resolved by `epp` before reaching
  Dbgi; we never see them.
- **DoS hardening.** Per the trust model, input comes from the
  user's own toolchain. We bound recursion at parse time to
  prevent stack overflow on malformed terms; we do not harden
  against attacker-tuned inputs.
- **Salsa, async, logging.** Sans-io per ADRs 0002 / 0003.
  This crate stays sans-io and `Send + Sync + 'static`. A
  salsa adapter is speculative ergonomics layered on the
  complete parse surface; per `simplicity.md` it waits for a
  caller to justify the shape.
- **`serde` impls.** The AST is a domain shape, not a wire
  shape. A serde bridge is speculative ergonomics; per
  `simplicity.md` it waits for a caller whose persistence
  or IPC workflow justifies the shape.
- **`probe(bytes: &[u8]) -> bool`.** ADR 0018 mandates `probe()`
  on every *file-reading* crate. This crate is not file-reading:
  its entry point takes a pre-decoded `erly_etf::Term`, not raw
  bytes. There is no meaningful byte-level probe because the crate
  never sees raw bytes. The file-reading path for Dbgi data is
  `erly-beam-format` (which does have `probe()`); callers call
  `erly-beam-format::probe` and `erly-beam-format::parse`, then
  pass the extracted abstract-code `Term` to this crate's
  `parse_forms`. Out of domain permanently.

### Deferred (with engineering reason)

In-domain functionality a reasonable tool builder would expect,
deferred for a concrete engineering reason.

- **Modifying / synthesising forms (builder API).** A
  `merl`-style builder for constructing abstract forms
  programmatically is sugar layered on the already-complete
  AST surface: every `Form` / `Expr` / `TypeExpr` variant has
  public fields, so code-gen callers construct via struct
  literal today. Per `simplicity.md`'s "zero-user abstraction
  is worse" rule a builder waits for a caller whose workflow
  justifies the shape. See also open question 1 (the borrowed
  AST shape, itself speculative ergonomics): if that ever
  ships, the builder shape composes with it additively.

### Shipped after original v0.1 plan

- **Compile-time integer expressions in type-range bounds.**
  The `absform.md` grammar's
  `af_singleton_integer_type` (per
  `lib/stdlib/src/erl_parse.yrl:1273-1276`) explicitly admits
  `af_unary_op(af_singleton_integer_type())` and
  `af_binary_op(af_singleton_integer_type())` in any
  type-position integer slot, including range bounds. Both
  unary negation (`{op, _, '-', <integer>}`) and binary
  compile-time operators (`+`, `-`, `*`, `div`, `rem`, `band`,
  `bor`, `bxor`, `bsl`, `bsr`) are fully supported: the parser
  folds them to `TypeExpr::Integer` (when the result fits `i64`)
  or `TypeExpr::BigInteger` (when it does not). Operands may
  themselves be nested `op` expressions; the fold recurses.
  `rand.erl`'s `-type uint64() :: 0..?MASK(64).` (line 670;
  `MASK(64)` expands to `(1 bsl 64) - 1`, which in Dbgi is
  `{op,_,'-',{op,_,'bsl',{integer,_,1},{integer,_,64}},{integer,_,1}}`)
  parses correctly. Semantics match Erlang: `div` truncates
  toward zero; `rem` sign follows the dividend; `bsl` / `bsr`
  are arithmetic; negative shift count reverses direction.
  Division or remainder by zero surfaces as
  `ParseError::IntegerOverflow`.

## Definition of done for v0.1

- The `Module`, `Form`, `Expr`, `Clause`, `TypeExpr`, `Anno`,
  and `ParseError` types and the three entry points
  (`parse_forms`, `parse_form`, `print_module` / `print_form`)
  implemented per the surface above. No `panic!` on user
  input; no `unwrap` outside tests.
- Every form variant in `absform.md` (sections "Module
  declarations and forms" through "Types") is exercised by at
  least one parse-success unit test.
- Every `ParseError` variant is exercised by at least one
  parse-failure unit test (hand-constructed bad term in,
  expected error variant out).
- Real-fixture test at
  `crates/erly-erl-ast/tests/realfixture.rs`: the `Dbgi` blob
  from `crates/erly-symbols/tests/fixtures/test_simple.beam`
  parses end-to-end to a `Module` whose name is `test_simple`,
  whose exports include `hello/0` and `add/2`, and whose `add/2`
  body is a single `BinOp::Add` over two `Var` patterns matching
  the source. Pretty-print round-trip emits `-module(test_simple).`
  plus both function names.
- Differential oracle (per ADR 0008) at
  `crates/erly-erl-ast/tests/fixtures/erl_ast_oracle.toml`,
  generated by `mise exec -- cargo xtask gen-erl-ast-oracle` driving
  `oracles/erl-ast/probe.erl` over a curated set of Erlang
  source modules (compiled in-probe via `compile:file/2` with
  `debug_info`). The probe captures each module's form list
  (as ETF bytes) plus a structural fingerprint (module name,
  export count, function names + arities, form-tag sequence).
  Oracle test asserts: decode the ETF, parse with our crate,
  re-compute the fingerprint, and verify it matches per case.
  The curated set covers every form variant, every expression
  category, comprehensions through OTP 29 (strict and zip
  qualifiers plus multi-valued LC/MC), `maybe`, binary patterns,
  type and spec forms (including remote types and bounded
  function types).
- Layer 2 entry in `crates/xtask/src/main.rs::layer_map`
  (depends on `erly-symbols`, `erly-etf`). All five gates
  green: `cargo build --workspace`, `cargo clippy --workspace
  --all-targets -- -D warnings`, `cargo test --workspace`,
  `cargo fmt --check --all`, `cargo xtask check-layers`.
- Public API has no `unsafe`, no panics on user input, and no
  `unwrap` in non-test code outside arity-checked extractors
  (where the invariant is documented and the panic path is
  unreachable by construction).
- Cross-toolchain real fixture at
  `crates/erly-erl-ast/tests/realfixture.rs`: the
  `cross_lang_calls_gleam.beam` fixture (Gleam-compiler-emitted
  Erlang abstract code, committed under
  `erly-symbols/tests/fixtures/`) parses end-to-end to a
  `Module` with a non-empty name and at least one form, and
  `print_module` emits a syntactically-valid `-module(...)`.
  declaration. Validates that the parser handles
  Gleam-via-Erlang-compiler Dbgi without assumptions about
  hand-written Erlang structure.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  Per-crate at-a-glance row in `02-roadmap.md` updated.

The following items from the original v0.1 plan are now shipped
or carry explicit engineering-bounded deferral:

- *Property tests with proptest generators.* Shipped at
  `crates/erly-erl-ast/tests/proptest_round_trip.rs`.
  The encode/decode pair under test is `print_module` (Form ->
  Erlang source string) and `parse_forms` (ETF Term -> Form,
  after OTP recompile via the `round_trip_probe.erl` escript).
  Covered in this suite:
  - Forms: `Module`, empty `Export`, `Import`, `Function`
    (zero-arity with literal body; one-arity with a bound
    variable parameter).
  - Expressions (in function bodies): `Atom`, `Integer`, `Nil`,
    `Tuple`, `Cons` list, `String` (printable ASCII), `BinOp`
    (Add/Sub/Mul), `UnaryOp` (Minus/Bnot), remote `Call`,
    `Match` (variable binding).
  - Type expressions (in `-type` forms): built-in `Call`
    (atom/integer/any/binary/boolean), atom literal, integer
    literal, `Tuple`, `List` (proper), `Union` (2-variant),
    `Var` (as `-type T(A) :: A`).
  - 5 proptest tests, 64 cases each; self-skips when `escript`
    is absent.
  Not yet covered by proptest generators (each with reason):
  - `case` / `if` / `receive` / `try` / `maybe` expressions --
    nested clause bodies expand the generator surface; clause-
    separator rules introduce inter-variant constraints that make
    shrinking fragile.
  - `LambdaFun` / `NamedFun` -- require arbitrary function bodies
    recursively; the fixed-depth recursion limit would blow up
    test time without a careful lazy-tree strategy.
  - Non-arithmetic `BinOp` (Send, list ops) -- operator precedence
    interaction with parenthesisation needs dedicated study.
  - `String` with non-ASCII codepoints -- the printer emits
    integer-list fallback; round-trip through OTP has codepoint
    encoding subtleties for rare values.
  - `BigInteger` / `Char` -- parseable and printable, but the OTP
    scanner's escape rules add equivalence edge cases that need
    dedicated study. (`Float` was on this list until the curated
    `float_literals_round_trip` test in `round_trip_realotp.rs`
    settled the rendering question; see below.)
  - `-spec` / `-callback` forms -- multi-clause specs with
    constraints interact with the TypeConstraint printer in ways
    not yet round-trip-verified under proptest.
  - `-record` / `-import_record` / native-record / `-compile`
    forms: raw `Term` values inside compile options and record default
    expressions require a controlled sub-strategy to avoid generating
    Terms that OTP rejects as type errors.
  - Non-empty `-export` lists -- enforcing that exported functions
    are defined in the same module requires cross-form generator
    coordination; covered by fixed-fixture tests in
    `round_trip_realotp.rs` instead.
- *Pretty-printer round-trip via OTP's `erl_parse` (per-fixture).*
  Shipped: `crates/erly-erl-ast/tests/round_trip_realotp.rs`
  covers 7 committed BEAM fixtures. The proptest suite above
  extends this to randomly generated modules.
  Remaining open question: fuzzing the printer output through
  `erl_parse` directly (without a compile step) to catch
  syntactic validity violations below the compiler-error level.
  Engineering blocker: requires a lightweight OTP-side harness
  that calls `erl_parse:parse_form/1` rather than
  `compile:file/2`, and returns parse errors rather than compile
  errors; the existing probe compiles to BEAM. Deferred until a
  shape is found to fail the current compile-level check without
  being caught by the existing proptest suite.
- *Fuzz target.* Same deferral posture as `erly-etf` and
  `erly-beam-format`.

## Performance budget

- Workload: typical input is a `Dbgi` `abstract_code` term for
  one module. Module sizes range from tens of forms (a small
  utility) to a few thousand forms (a heavy stdlib module like
  `erlang.erl` or `lists.erl`, expanded with all `-spec`s).
  The pre-decoded `Term` is in memory; we walk it once.
- Budget:
  - Parse a small module (~50 forms): under 100 microseconds.
    Bounded by per-form allocation and atom interning (atoms
    already interned at ETF decode time, so reuse is cheap).
  - Parse a large stdlib-shaped module (~2000 forms with
    type-heavy specs): under 5 milliseconds. Linear in form
    count, with per-clause and per-type-expr allocation. Type
    expressions parse from borrowed ETF terms, allocating the
    typed output without cloning compound wire containers.
    Integer scalar extraction borrows ETF terms, including every
    codepoint in string literals, rather than cloning wire values.
    Owned form and expression tuple fields advance through the
    original ETF vector in order, without shifting the remaining
    terms for each field.
  - Pretty-print of the parsed module: within a small factor
    of parse cost. Large integer literals use the workspace
    `num-bigint` radix conversion and append one ASCII digit
    vector without repeated whole-byte zero scans. Other scalar
    values format directly into the printer buffer without
    allocating temporary strings. Borrowed sub-form entry points
    render declaration and type-expression trees without cloning
    their AST storage.
  - Structural equivalence consumes each direct cons spine once
    and completes in linear time. Proper integer suffixes collapse
    to strings without rescanning every remaining tail.
  - Allocation: one `Vec` per compound shape (clause body,
    tuple, list, type union, ...). Atoms reuse `Arc<str>` from
    `erly-symbols`. Annotation file paths and source-token text
    also use immutable `Arc<str>` storage so AST clones share
    those payloads. No interning beyond what the ETF crate
    already paid for.
- Benchmarks: deferred -- see Open questions. Per ADR 0015
  shape 2 (hot-path crate, deferred with trigger): v0.1
  prioritises correctness (every form variant exercised by the
  curated source list, every error variant by hand-built unit
  tests); measurement comes when a caller surfaces a workload
  the budget needs to be defended against. When the trigger
  fires, the Criterion target at
  `crates/erly-erl-ast/benches/parse.rs` ships with three
  input sizes: a small synthetic module, the `test_simple.beam`
  Dbgi blob, and a hand-committed ~200-form module fixture
  (compile-once, commit-the-bytes; no live compilation in the
  bench harness).

## Test strategy

- **Unit tests.** Per-form parse-success: hand-constructed
  `Term` for each absform shape, asserting the parsed `Form`
  matches a hand-written expected value. Per-`ParseError`
  parse-failure: hand-constructed malformed `Term`, asserting
  the specific error variant. Per-expression-category and
  per-type-expression unit tests in the same shape.
- **Real fixtures.** The `Dbgi` blob from `test_simple.beam`
  (committed under `erly-symbols/tests/fixtures/`,
  re-extracted at test time via `erly-beam-format`) is the
  primary realfixture. The cross-language Gleam fixture
  (`cross_lang_calls_gleam.beam`) is also in scope because
  Gleam targets Erlang source which goes through the Erlang
  compiler -- its `Dbgi` is `erl_abstract_code`-shaped just
  like a hand-written Erlang module. **Elixir is out of scope**
  for this crate's realfixture surface: Elixir's `:elixir_erl`
  Dbgi backend produces a different metadata shape that
  `erly-beam-format` surfaces as `DebugInfo::Elixir { metadata,
  specs }`, not `DebugInfo::Erlang`. Anything in scope here is
  by construction Erlang-compiler output.
- **Round-trip property tests.** `tests/proptest_round_trip.rs`.
  Per-form proptest generators (literals as leaves, compound
  shapes bounded to depth <= 3) compose into a `Module`
  generator. Top-level invariant: `parse_forms(encode(arbitrary_
  module)) == arbitrary_module` after Anno-normalisation.
  Pretty-printer parseability is covered by the round-trip
  real-OTP fixture tests, not by the structural oracle below.
- **Pretty-printer round-trip via OTP recompile**
  (`tests/round_trip_realotp.rs`): parse `Dbgi` -> `Module`,
  pretty-print, feed through `round_trip_probe.erl`, parse back,
  compare under Anno-equivalence, over 7 committed BEAM fixtures.
  Self-skips via `escript_available()` when the BEAM toolchain is
  absent. `float_literals_round_trip` in the same file drives a
  hand-built module of curated float literals through the same
  probe and asserts each value comes back as `Expr::Float` with
  bit-identical value. The curated set is what proves the float
  rendering rule: `Display` for `f64` drops the fractional part of
  an integer-valued float (`1.0` -> `1`, `1e16` ->
  `10000000000000000`), which `erl_scan` reads as an integer
  token, so the printer appends `.0` when its rendering carries
  no `.`. `Debug` is not usable in its place: it switches to
  exponent notation at the extremes, and `erl_scan` rejects a
  decimal-point-less mantissa (`erl_scan:string("1e16.")` is
  `{error, {_, erl_scan, {illegal, integer}}}`). The rule itself
  lives once, in `erly_etf::push_float_literal`; this crate calls
  it rather than carrying a local copy.
- **Printer unit tests** (`tests/printer_unit.rs`, 101 tests):
  per-form pretty-printer output assertions.
- **Differential oracle (ADR 0008).** `tests/erl_ast_oracle.rs`.
  `mise exec -- cargo xtask gen-erl-ast-oracle` drives
  `oracles/erl-ast/probe.erl` over a curated source list. The
  probe per source compiles a temporary source file via
  `compile:file/2` with `debug_info`, captures the absform list
  as ETF bytes, and produces a structural fingerprint. The
  oracle test asserts that our decoded / parsed AST matches
  that committed fingerprint.
- **Curated source list.** Covers every `absform.md` section:
  every attribute form, every expression variant, every
  control flow shape, every type expression, every
  comprehension qualifier, OTP-25 `maybe`, OTP-26 map
  generators, OTP-28 strict and zip qualifiers, OTP-29
  multi-valued list / map comprehensions, every binary type spec, records with
  defaults and types, multi-clause specs with constraints.
  ~80-120 entries; the explicit enumeration is the test
  surface.
- **Fuzz target.** Deferred. Same posture as `erly-etf` and
  `erly-beam-format`: oracle + property tests + per-error
  unit tests cover the wire-shape branches. Fuzzing
  infrastructure is not yet in the workspace; the trigger
  for adding it is a regression that the existing oracle /
  property / unit coverage fails to catch.

## Runtime stance

Sans-io. Pure data + parsers. `Send + Sync + 'static` AST
values. Std-only at the public surface plus `erly-symbols` and
`erly-etf`. No async, no salsa, no logging. The pretty-printer
allocates a `String`; a streaming `io::Write`-shaped variant is
speculative ergonomics (open question 3).

## Open questions

Deferred design decisions and speculative ergonomics, each with
the reason it is waiting. Items resolved after v0.1 shipped are
recorded in Definition of done rather than removed silently.

1. **Borrowed vs owned AST.** Speculative ergonomics. v0.1
   ships an owned AST (the parser consumes the input `Term`
   and moves what it can; compound shapes still allocate
   fresh `Vec`s). A borrowed `Module<'a>` shape that points
   back into the input `Term` would save those allocations
   for short-lived walks. The cost-benefit is unclear without
   a caller profile showing AST-clone cost as significant;
   the current owned shape is a correct default and the
   parsing cost dominates short-lived walks today. Per
   `simplicity.md` it waits for a caller that measures
   allocation pressure.
2. **`TypePredefined` exhaustive enum.** Speculative
   ergonomics. v0.1 surfaces all built-in types (`any`,
   `none`, `pid`, ...) as `TypeCall` with a known-atom name.
   A `TypePredefined` enum that exhaustively matches the OTP
   built-ins would let callers `match` without atom-equality
   checks. The functional surface is complete; the enum is
   sugar. The real design question is enumerating the OTP
   built-in type list and taking a version-stability stance
   on additions; per `simplicity.md` it waits for a caller
   (likely `erly-spec`) whose match ergonomics justify the
   work.
3. **Streaming pretty-printer.** Speculative ergonomics. v0.1
   allocates a `String`. An `io::Write`-shaped variant has
   clear shape. That API surface should be designed alongside
   the printer's failure-handling model (write errors,
   partial output); per `simplicity.md` it waits for a caller
   whose large-module or log-streaming workflow justifies the
   shape.
4. **Position-info normalisation.** Speculative ergonomics.
   Dbgi-stored ANNOs are typically integer lines, but compile
   options or richer-anno features can produce `{Line, Col}`
   tuples or property-list shapes. v0.1 decodes all three.
   Whether callers benefit from a guaranteed normalised shape
   post-parse is unclear; per `simplicity.md` it waits for a
   caller that expresses a canonical-shape preference.
5. **Performance benchmark suite.** Deferred per ADR 0015
   shape 2. The performance-budget bullets are workload-
   described, not measured. Engineering reason: the Criterion
   benches are not yet authored; the perf-budget number would
   be guessed without a real workload. When the trigger
   fires, the bench ships at `crates/erly-erl-ast/benches/parse.rs`
   with a hand-committed ~200-form module fixture
   (compile-once, commit-the-bytes; no live compilation in
   the bench harness). Trigger: a caller surfaces a workload
   the budget needs to be defended against.
6. **Fuzz target.** Deferred. Same posture as `erly-etf` and
   `erly-beam-format`. Engineering reason: fuzz harness and
   corpus infra are not yet in the workspace. Trigger: a
   parser regression escapes the curated oracle source list
   and per-error unit tests.
7. **Broader proptest generators.** v0.1 ships proptest
   coverage in `tests/proptest_round_trip.rs` for
   representative top-level forms and expressions. The
   oracle's curated source list is the load-bearing wire-
   shape coverage; expanding random generation across the
   full AST is additional coverage. Trigger: a regression
   surfaces outside the current oracle / proptest overlap.
8. **Pretty-printer round-trip as a generated oracle.**
   `tests/round_trip_realotp.rs` proves selected committed BEAM
   fixtures can parse, print, recompile through OTP, and parse back
   to an equivalent AST. Engineering reason for deferring more:
   this is not yet folded into the generated oracle corpus, so the
   curated `inputs.toml` cases do not all get pretty-printer
   reparse coverage. Trigger: a caller needs guaranteed
   printer-output validity for every oracle source shape.
9. **Oracle fingerprint depth.** The current fingerprint is
   `module:M|exports:N|functions:[name/arity,...]|forms:
   [tag,...]`. It catches form-tag drift and function
   signature drift, but not body-shape regressions inside
   spec result types or function bodies. Engineering reason:
   extending the fingerprint to descend into spec result types
   and per-function body tag sequences is concrete xtask probe
   work not yet done. Trigger: a regression escapes the
   curated coverage.
10. **Richer-anno real fixture.** The existing real fixtures
    cover integer-line and `{Line, Column}` tuple ANNOs. A real
    fixture from a BEAM compiled with property-list ANNOs
    (the `erl_anno` property-list shape with `file`, `generated`,
    `record`, `text`) would validate that decode path against
    real compiler output. Engineering reason: no such committed
    fixture exists yet. Trigger: a caller needs that
    ANNO variant validated against real output.

## Notes on design choices

Three load-bearing decisions, surfaced briefly because the
alternatives are tempting:

- **One `Expr` enum spanning expression *and* pattern positions.**
  Splitting `Expr` and `Pattern` into separate enums would let
  the type system reject pattern-illegal expressions (and vice
  versa) at compile time. The cost is duplicating every leaf
  variant and every shared compound (tuple, cons, map). OTP's
  own representation conflates them in a single grammar branch
  (`expr_max`, `pattern`); a static analyser layer can refine
  if it needs to. v0.1 follows OTP.
- **Records preserved, not desugared.** Dbgi stores `record`
  forms verbatim. Callers that want field-index resolution
  apply their own pass, sourcing field offsets from the record
  declarations on the same `Module`. Forcing desugaring at
  parse time would lose information callers might care about
  (which fields were referred to by name vs index, source-level
  comments adjacent to a field).
- **No `serde`, no `Display` for `Expr`.** The pretty-printer
  is the documented `Display`-shaped path; we do not implement
  `Display` for individual `Expr` variants because the
  contextual rules (operator precedence, parentheses, line
  continuations) only make sense at the form level.
- **`LocalFun` carries `Box<Expr>` positions, not bare
  scalars.** The absform grammar (`absform.md` lines 206-208)
  specifies `{'fun', ANNO, {function, Rep(M), Rep(F), Rep(A)}}`
  for the four-position (remote) form, where each of M, F, A is
  a full expression representation. Real OTP stdlib code uses
  this with a variable in the module slot: `fun Mod:handle_call/3`
  in `gen_server.erl`. Using `Box<Expr>` rather than `Atom` /
  `u32` directly models the grammar correctly and avoids a second
  widening pass if name or arity positions are ever variable. For
  the two-position `fun F/A` form, OTP emits bare atoms/integers
  (not wrapped expression nodes); the parser synthesises
  `Expr::Atom` / `Expr::Integer` to keep the variant shape
  uniform. Callers that only care about the common constant
  case pattern-match `Expr::Atom` / `Expr::Integer` on the
  inner `Box`.

## Notes on shape

The public API is designed against
`erts/doc/guides/absform.md` as the canonical reference.
Wire-format shapes (form-tag tuples, expression-tag tuples,
type-expression-tag tuples, ANNO encoding) come from that doc
and `lib/stdlib/src/erl_parse.yrl`; the typed enums and the
`ParseError` shape are this crate's choices.
