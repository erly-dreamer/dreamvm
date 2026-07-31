# erly-core-erlang

Status: ready
Release: v0.1
Layer: 3 (depends on `erly-symbols`, `erly-etf`)

## What this crate is

A typed view over Erlang's *Core Erlang* intermediate representation:
the simplified syntactic form the OTP compiler emits between the
abstract format (`erly-erl-ast`) and Kernel Erlang. Core Erlang is
closer to lambda calculus than to Erlang source: explicit binding,
no implicit guards, expressions and patterns share one syntactic
category, and all functions take a fixed arity. Some analyzers
prefer this representation; others are happy with abstract format.
Both representations coexist by design.

The crate exposes:

- A `Module` value modelling the `c_module` record.
- A `Cerl` enum modelling the 25 cerl tree records (alias, apply,
  binary, bitstr, call, case, catch, clause, cons, fun, let,
  letrec, literal, map, map_pair, opaque, primop, receive, record,
  record_pair, seq, try, tuple, values, var) — Core Erlang treats
  these as a single category whose context (expression / pattern /
  guard) is positional, so the Rust shape mirrors cerl directly.
- One entry point at v0.1: `from_term` accepting `&erly_etf::Term`
  (the natural input when the value comes from
  `compile:forms(_, [to_core, binary])` via RPC or a captured ETF
  blob). Text parsing via `from_source_bytes` is deferred; see
  *Out of scope -> Deferred*.
- A `render` function emitting Core Erlang source text matching
  `core_pp.erl`'s output best-effort. Layout is for human
  inspection and diverges from `core_pp`; the token-level
  rendering is held to OTP acceptance -- the oracle corpus,
  rendered, compiles through `core_scan` / `core_parse` /
  `from_core`. There is no erly text parser at v0.1, so that
  round trip runs against OTP's.

This crate does **not** lift abstract-format forms (erly-erl-ast)
into Core Erlang. The OTP compiler does that via `v3_core.erl`
(~5000 lines of subtle transformations); porting that pass is a
separate crate's work (see *Out of scope -> Out of domain*).
Callers that want Core Erlang from a `.beam`'s Dbgi abstract
forms today either drive `compile:forms` over RPC or use a
captured oracle.

This crate is **not** a Core Erlang interpreter, type-checker, or
optimiser. It surfaces the typed shape; callers reason about it.

References (each treated as authority — no fabrication):

- `~/github/erlang/otp/lib/compiler/src/core_parse.hrl` (record
  definitions — 25 cerl trees + c_module).
- `~/github/erlang/otp/lib/compiler/src/cerl.erl` (constructor /
  accessor / pattern-helper API; treat as the semantic dictionary
  for what each field means).
- `~/github/erlang/otp/lib/compiler/src/core_parse.yrl` (Yacc
  grammar for the textual `.core` format; reference for the deferred
  text parser).
- `~/github/erlang/otp/lib/compiler/src/core_scan.erl` (lexer for
  the textual format; reference for the deferred text parser).
- `~/github/erlang/otp/lib/compiler/src/core_pp.erl` (pretty-
  printer; the output `render` matches best-effort).
- `https://www.it.uu.se/research/group/hipe/cerl/doc/core_erlang-1.0.3.pdf`
  (the Core Erlang language definition).

## Scope

A single crate exposing a typed `Module` value, a `Cerl` enum,
one entry point (`from_term`), a best-effort pretty-printer, and
a typed `CoreErlangError`.

### Input shape

```text
pub fn from_term(term: &erly_etf::Term) -> Result<Module, CoreErlangError>;
pub fn render(module: &Module) -> String;
```

`from_term` accepts a `Term` shaped as the canonical c_module
6-tuple `{c_module, Anno, Name, Exports, Attrs, Defs}`; foreign
shapes return `CoreErlangError::NotCoreModule`.

`render` returns text matching `core_pp.erl`'s output best-effort.
It is for human inspection: layout (indentation width, tabs,
clean-mode `%% Line N` comments, string literals rendered as
integer lists) diverges from `core_pp` and is not a stable
contract.

What *is* pinned, because it decides whether the output is Core
Erlang at all, is that OTP reads the rendering back. Every module
in the oracle corpus, rendered and pushed through
`core_scan:string/1` -> `core_parse:parse/1` ->
`compile:forms(_, [from_core, binary])`, compiles
(`tests/round_trip_realotp.rs`). Two token-level rules carry that:

- **Atoms are always single-quoted**, with `io_lib:write_string/2`
  escaping. Core Erlang has no unquoted-atom form -- `core_pp`'s
  `core_atom/1` is `io_lib:write_string(atom_to_list(A), $')` and
  `core_scan` only enters an atom on a leading `'`; a bare `foo`
  scans as a keyword token.
- **Float literals are byte-for-byte `float_to_list/1`**, the BIF
  `core_pp` itself uses: one leading digit, twenty fractional
  digits, and a signed exponent zero-padded to at least two digits
  (`1.23450000000000002842e+02`). `core_scan` is looser than that
  (`scan_exponent/5` makes the sign optional and imposes no digit
  count), so parity here buys diffability against `erlc +to_core`
  output rather than parseability.

There is still no *erly* text parser to round-trip through; the
round trip above uses OTP's.

### Output shape

```text
pub struct Module {
    pub anno: Anno,
    /// Module name as a literal atom term (cerl uses `c_literal`
    /// here; we surface the underlying atom directly because the
    /// well-formedness of c_module requires it).
    pub name: erly_symbols::Atom,
    /// Exported function names with arities. cerl wraps each as
    /// `c_fname{name, arity}` (a c_var with a `{Name, Arity}` tag);
    /// we surface the typed pair.
    pub exports: Vec<FunctionName>,
    /// Module attributes: `[(Key, Value)]` where Key is an atom and
    /// Value is a literal term.
    pub attrs: Vec<(erly_symbols::Atom, Cerl)>,
    /// Function definitions: `[(FunctionName, c_fun)]`.
    pub defs: Vec<(FunctionName, Cerl)>,
}

pub struct FunctionName {
    pub name: erly_symbols::Atom,
    pub arity: u32,
}

/// A cerl tree node. cerl treats expressions, patterns, and guards
/// as one syntactic category; context is determined by position
/// (a `Cerl` under `c_clause.pats[0]` is a pattern, under
/// `c_clause.body` is an expression). Callers that want
/// pattern-only or expression-only views build their own typed
/// projections.
pub enum Cerl {
    Alias(CAlias),
    Apply(CApply),
    Binary(CBinary),
    Bitstr(CBitstr),
    Call(CCall),
    Case(CCase),
    Catch(CCatch),
    Clause(CClause),
    Cons(CCons),
    Fun(CFun),
    Let(CLet),
    Letrec(CLetrec),
    Literal(CLiteral),
    Map(CMap),
    MapPair(CMapPair),
    Opaque(COpaque),
    Primop(CPrimop),
    Receive(CReceive),
    Record(CRecord),
    RecordPair(CRecordPair),
    Seq(CSeq),
    Try(CTry),
    Tuple(CTuple),
    Values(CValues),
    Var(CVar),
}

/// Annotation list. cerl annotations are arbitrary terms (used for
/// line numbers, types, tracking metadata). v0.1 carries them as
/// `Vec<erly_etf::Term>`; callers that want typed projections
/// over specific annotation shapes (e.g. `[location, ...]`,
/// `[compiler_generated]`) build their own helpers.
pub type Anno = Vec<erly_etf::Term>;

pub struct CAlias { pub anno: Anno, pub var: Box<Cerl>, pub pat: Box<Cerl> }
pub struct CApply { pub anno: Anno, pub op: Box<Cerl>, pub args: Vec<Cerl> }
pub struct CBinary { pub anno: Anno, pub segments: Vec<CBitstr> }
pub struct CBitstr {
    pub anno: Anno,
    pub val: Box<Cerl>,
    pub size: Box<Cerl>,
    pub unit: Box<Cerl>,
    pub type_: Box<Cerl>,
    pub flags: Box<Cerl>,
}
pub struct CCall {
    pub anno: Anno,
    pub module: Box<Cerl>,
    pub name: Box<Cerl>,
    pub args: Vec<Cerl>,
}
pub struct CCase { pub anno: Anno, pub arg: Box<Cerl>, pub clauses: Vec<Cerl> }
pub struct CCatch { pub anno: Anno, pub body: Box<Cerl> }
pub struct CClause {
    pub anno: Anno,
    pub pats: Vec<Cerl>,
    pub guard: Box<Cerl>,
    pub body: Box<Cerl>,
}
pub struct CCons { pub anno: Anno, pub hd: Box<Cerl>, pub tl: Box<Cerl> }
pub struct CFun { pub anno: Anno, pub vars: Vec<Cerl>, pub body: Box<Cerl> }
pub struct CLet { pub anno: Anno, pub vars: Vec<Cerl>, pub arg: Box<Cerl>, pub body: Box<Cerl> }
pub struct CLetrec { pub anno: Anno, pub defs: Vec<(Cerl, Cerl)>, pub body: Box<Cerl> }
pub struct CLiteral { pub anno: Anno, pub val: erly_etf::Term }
pub struct CMap {
    pub anno: Anno,
    /// Either a c_literal carrying the empty map (`#{}`) for map
    /// construction or a c_var for map update. Stored as a generic
    /// Cerl to match cerl's typing.
    pub arg: Box<Cerl>,
    pub es: Vec<Cerl>,
    pub is_pat: bool,
}
pub struct CMapPair {
    pub anno: Anno,
    /// One of the `assoc` / `exact` literal atoms.
    pub op: Box<Cerl>,
    pub key: Box<Cerl>,
    pub val: Box<Cerl>,
}
pub struct COpaque { pub anno: Anno, pub val: erly_etf::Term }
pub struct CPrimop { pub anno: Anno, pub name: Box<Cerl>, pub args: Vec<Cerl> }
pub struct CReceive {
    pub anno: Anno,
    pub clauses: Vec<Cerl>,
    pub timeout: Box<Cerl>,
    pub action: Box<Cerl>,
}
pub struct CRecord {
    pub anno: Anno,
    pub arg: Box<Cerl>,
    pub id: Box<Cerl>,
    pub es: Vec<Cerl>,
}
pub struct CRecordPair {
    pub anno: Anno,
    pub key: Box<Cerl>,
    pub val: Box<Cerl>,
}
pub struct CSeq { pub anno: Anno, pub arg: Box<Cerl>, pub body: Box<Cerl> }
pub struct CTry {
    pub anno: Anno,
    pub arg: Box<Cerl>,
    pub vars: Vec<Cerl>,
    pub body: Box<Cerl>,
    pub evars: Vec<Cerl>,
    pub handler: Box<Cerl>,
}
pub struct CTuple { pub anno: Anno, pub es: Vec<Cerl> }
pub struct CValues { pub anno: Anno, pub es: Vec<Cerl> }
pub struct CVar { pub anno: Anno, pub name: VarName }

pub enum VarName {
    /// Plain variable name (ASCII identifier; cerl uses atoms here).
    Atom(erly_symbols::Atom),
    /// `{Name, Arity}` -- the c_fname shape used for module-level
    /// function references and exports.
    FunctionName(FunctionName),
    /// Numeric variable id (cerl can use small integers as
    /// generated names).
    Integer(i64),
    /// Compiler-generated numeric variable id outside the i64 range.
    /// Carries the raw ETF `BigInt` so the value is preserved without
    /// lossy coercion.
    BigInt(erly_etf::BigInt),
}
```

### Error type

```text
pub enum CoreErlangError {
    /// The top-level term is not the canonical c_module 6-tuple.
    NotCoreModule,

    /// A cerl tree node has the wrong tag, arity, or shape (e.g.
    /// `c_apply` with 4 elements instead of 3).
    BadShape { node: &'static str, detail: String },

    /// A literal-term slot (e.g. module name) is not the expected
    /// type (atom, integer, etc.).
    NotLiteralAtom,

    /// The `is_pat` field on c_map carries a non-boolean value.
    /// (This is a structural invariant in cerl; surfacing it is
    /// load-bearing for downstream pattern-vs-expression analysis.)
    NotBoolean { field: &'static str },
}
```

`CoreErlangError` implements `std::error::Error` and `Display`.

### Re-exports

```text
pub use erly_etf::{BigInt, Term};
pub use erly_symbols::Atom;
```

`from_term` takes a `Term`, `CLiteral::val` carries one,
`VarName::BigInt` a `BigInt`, and every module / function / atom name
in the tree is an `Atom`.

### Differential oracle

Per ADR 0008 the oracle pins our `from_term` decoder against
the canonical OTP-produced ETF shape. The probe.erl escript
compiles each curated module via `compile:forms(_, [to_core,
binary, no_copt])` and writes the c_module ETF (hex-encoded);
`tests/oracle.rs` decodes each fixture via
`erly_etf::decode_with_prefix` -> `from_term` and asserts
structural shape (module name + export list + per-fixture
sentinel values that pin the field-walk).

The oracle drops the text-comparison leg that would require
`from_source_bytes`; outputs are ETF-only assertions at v0.1.
The `.core.txt` files produced by probe.erl are committed as
reference material for the deferred text-parser follow-on.

Per-fixture assertions explicitly check:

- `module.name` equals the expected atom.
- `module.exports` is non-empty.
- A representative structural sentinel that catches regressions
  in the field walk:
  - `arith`: defs contain a function named `add/2`.
  - `case_expr`: at least one `Cerl::Case` appears in a def body.
  - `funs`: at least one `Cerl::Fun` is nested inside another Fun
    body (the inner anonymous fun).
  - `try_catch`: at least one `Cerl::Try` appears in a def body.
  - `binary`: at least one `Cerl::Binary` appears in a def body.
  - `map`: at least one `Cerl::Map` appears in a def body.
  - `receive_block`: at least one `Cerl::Primop` and
    `Cerl::Letrec` appear in a def body (OTP lowers `receive`
    blocks to a letrec + `recv_peek_message` / `recv_wait_timeout`
    primop pattern before the Core Erlang stage under `no_copt`).
  - `records`: at least one `Cerl::Tuple` appears in a def body
    (records lower to tagged tuples in core).

Curated inputs cover (each one a small, hand-written `.erl`):

- `arith.erl` -- basic integer arithmetic, exports a single fn,
  exercises c_apply / c_call / c_literal / c_var.
- `case_expr.erl` -- pattern matching, exercises c_case / c_clause
  / c_alias / c_cons / c_tuple.
- `funs.erl` -- anonymous and named funs, exercises c_fun / c_let
  / c_letrec.
- `try_catch.erl` -- exception handling, exercises c_try / c_catch
  / c_primop.
- `binary.erl` -- binary construction and pattern, exercises
  c_binary / c_bitstr.
- `map.erl` -- map literal + map update + map pattern, exercises
  c_map / c_map_pair (both `is_pat=true` and `is_pat=false`).
- `receive_block.erl` -- `receive ... after` with a timeout;
  OTP lowers to letrec + recv_peek_message / recv_wait_timeout
  primops.
- `records.erl` -- record use. Because `no_copt` lowers Erlang records to
  tagged tuples before the Core Erlang stage, c_record / c_record_pair nodes
  do not appear in this fixture's ETF output. The oracle sentinel for this
  fixture pins `Cerl::Tuple` (the actual lowered shape). c_record /
  c_record_pair decoder coverage comes from unit tests in `tests/unit.rs`
  (`from_term_c_record_in_def`, `from_term_c_record_pair_in_def`).

## Out of scope

### Out of domain

- **Lifting abstract format to Core Erlang.** The OTP compiler's
  `v3_core.erl` does this via ~5000 lines of careful
  transformation: `case`-of-`if` lowering, list-comprehension
  desugaring, guard-to-call rewriting, scope-shadowing,
  fun-name-uniquing, and so on. Per scope-and-completeness's
  out-of-domain framing, this is a *different crate's domain*: a
  notional `erly-erl-ast-lift` that lives next to the AST it
  translates from. Out-of-domain rather than deferred because
  the work warrants its own focused crate, not a v0.2 of this
  one.
- **Core Erlang interpretation / evaluation.** Side-effecting
  semantics live above this crate; we surface the syntactic
  shape only.
- **Type information from `c_opaque` annotations.** The compiler
  tucks Dialyzer-format annotations into `c_opaque.val`; reading
  that out is the typing pipeline's job, not this crate's.
- **Linting / well-formedness checks.** `core_lint.erl` does this
  upstream. We accept any cerl tree that fits the structural
  schema; semantic checks (variable scoping, unique function
  names, well-typed map operations) belong in a notional
  `erly-core-erlang-lint` caller.

### Deferred (with engineering reason)

- **Text parser (`from_source_bytes`) and text round-trip
  property.** Core Erlang's textual format (`core_parse.yrl`,
  ~600 lines of grammar; `core_scan.erl`, ~530 lines;
  `core_pp.erl`, ~600 lines of pretty-printer) is its own
  substantial port. v0.1 ships ETF-only, which is the natural
  input from `compile:forms(_, [to_core, binary])` and
  `compile:file(_, [to_core, binary])`. Tools that need to parse
  `.core` text files directly (rather than the binary form) are
  unblocked by `compile:file(_, [to_core, binary])` plus our
  `from_term` until the text parser lands. *Engineering reason:*
  porting the scanner, parser, and the matching subtleties of
  core_pp output is a multi-day effort that is its own focused
  work unit; bundling a half-working text path into v0.1 would
  muddy the ETF surface's ready bar.

### Speculative ergonomics (ship when a caller anchors the shape)

Sugar layered on the already-complete ETF surface, or
presentation concerns on `render` (which is documented as
best-effort). Per `scope-and-completeness.md`, "no caller yet"
is a valid reason to wait for speculative ergonomics: the
functional surface is complete without them.

- **Borrowed (zero-copy) text parser.** Contingent on the
  deferred text parser landing first. Once an owning parser
  exists, a borrowed variant is feasible (Core Erlang's grammar
  is regular enough); the allocation cost it would save is not
  under pressure from any known caller.
- **Pretty-print stability across OTP versions.** `render`
  matches `core_pp.erl` output for the pinned OTP version. If a
  future OTP bump changes formatting (ordering of attributes,
  exact whitespace), the render is no longer textually stable
  but remains structurally valid. Structural round-trip is the
  invariant that matters; textual stability is a presentation
  concern with no known caller (an LSP-grade formatter wanting
  byte-stable diffs would anchor the shape).
- **Source-format newline preservation.** Core Erlang text
  includes line annotations; v0.1 carries them in the `Anno`
  vec but does not preserve original whitespace through any
  round-trip. Byte-for-byte round-trip is a formatter concern;
  `render` is documented as best-effort and no caller has
  surfaced a formatter workload.
- **Byte-exact layout.** `render`'s indentation, its handling of
  clean-mode `%% Line N` comments, and its rendering of string
  literals as integer lists all differ from `core_pp`. Closing
  those is the pretty-printer half of the deferred text-format
  work above, and needs a caller with a diff-stable workload to
  anchor the shape. Float and atom rendering are *not* on this
  list: both are byte-exact against `float_to_list/1` and
  `core_atom/1` and pinned by `tests/round_trip_realotp.rs`,
  because token-level divergence there decides whether OTP can
  read the output back at all.

## Definition of done for v0.1

- All 25 cerl-tree types (`CAlias` ... `CVar`) plus `Module` and
  `FunctionName` defined with the documented field shapes.
- `from_term` and `render` implemented. Total over input shapes
  (no panics on user input).
- `CoreErlangError` with FOUR variants (`NotCoreModule`,
  `BadShape`, `NotLiteralAtom`, `NotBoolean`) reachable via tests.
- Curated oracle corpus (eight `.erl` inputs above) committed at
  `crates/xtask/oracles/core-erlang/`.
- `gen-core-erlang-oracle` xtask command regenerates the corpus
  against the `mise.toml`-pinned OTP.
- Per-fixture structural assertion test (`tests/oracle.rs`,
  20 tests): for each curated input, ETF-decoded `Module` passes
  module-name, exports, and structural sentinel checks.
- `render` covered by `src/print.rs` (37 inline tests):
  per-cerl-node rendering correctness; module-level `render`
  round-trip over a minimal constructed `Module`.
- `render` output accepted by OTP's own Core Erlang front end for
  every oracle fixture, and float literals round-tripping
  bit-exactly through a loaded module
  (`tests/round_trip_realotp.rs`, 2 tests).
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`.
- All five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and
  `02-roadmap.md` row updated.

## Trust model

Inputs are user-supplied Core Erlang from the user's own OTP
toolchain. Same-access caveat applies. The parser fails clean on
malformed input (returns `Err`, never panics). Per ADR's
foundation-tier trust posture: caps fail clean on corrupt input
but are not tuned to defeat attackers.

## Performance budget

- Workload: per-module Core Erlang decode. A typical analysis
  run processes hundreds to a few thousand modules; per-call
  cost is dominated by allocation depth (Core Erlang trees are
  highly nested for non-trivial modules).
- Budget: under 5 milliseconds per `from_term` call on a typical
  module-sized cerl tree (kernel.beam's largest module).
- Pretty-print indentation reserves each newline's complete output
  width and appends spaces from fixed slices without per-space pushes
  or temporary strings. Binary and bit-binary segments format byte
  values and partial-tail widths directly into the render buffer.
  Big-integer literals and variable names share one decimal converter
  that writes into the render buffer and shrinks the active magnitude
  after each long-division pass.
  Clean-mode annotation filtering streams retained terms into the
  formatter without allocating a temporary collection per node.
- Benchmarks: not earned at v0.1. The budget number above is a
  workload-described target, not a measurement. Same posture as
  the phase-6 view crates: the budget is defended with a
  `crates/erly-core-erlang/benches/parse.rs` benchmark when a
  caller surfaces a hot decode workload.

## Test strategy

- **Unit tests** (`tests/unit.rs`): per-error-variant
  tests with hand-constructed invalid inputs; per-cerl-record
  happy-path decode tests via `from_term`. Note: c_record /
  c_record_pair / c_opaque coverage lives entirely here because
  `no_copt` lowers Erlang records to tagged tuples before the
  Core Erlang stage -- these nodes do not appear in the oracle
  fixture ETF outputs.
- **Real fixtures** (`tests/realfixture.rs`): iterates
  the full oracle-output directory, runs `from_term` on each ETF
  blob, asserts `min_exports` and `min_defs` per a static fixture
  table. Complements `tests/oracle.rs` (structural sentinels per
  fixture) with a completeness-style assertion.
- **Differential oracle** (`tests/oracle.rs`, ADR 0008):
  per-fixture structural assertions confirm the ETF decoder
  produces correctly-shaped `Module` values for every curated
  OTP-produced input.
- **Inline `render` tests** (`src/print.rs`):
  per-cerl-node rendering correctness; CVar / CAtom / CLit
  display; tuple and list rendering; fun / letrec / apply;
  try/catch; atom quoting and escaping; float literals pinned
  against `float_to_list/1` text and re-parsed for bit-exactness;
  module-level `render` round-trip over a minimal constructed
  `Module`.
- **Round trip through OTP** (`tests/round_trip_realotp.rs`,
  2 tests): renders each oracle fixture and requires OTP's own
  `core_scan` / `core_parse` / `from_core` compiler to accept the
  result, and renders a curated float set whose values are read
  back off a loaded module and compared bit-for-bit, with the
  rendered text compared against `float_to_list/1` from the same
  node. The probe lives at
  `crates/xtask/oracles/core-erlang/round_trip_probe.erl`;
  availability-gated on `escript` rather than `#[ignore]`d, so it
  runs in the standard gate wherever the BEAM toolchain is
  present.
- **No round-trip *property* test at v0.1.** The round trip above
  is a curated corpus, not a generator: a property test would
  want a `Module` generator, and the arbitrary-cerl-tree shapes it
  would produce are not all well-formed enough for `core_lint` to
  accept. Deferred with the text parser.
- **No fuzz target at v0.1.** Input space is bounded by
  `erly-etf` (already fuzz-tested). A libfuzzer target here is
  speculative ergonomics until a real-world Core Erlang corpus
  exposes a parser bug.

## Runtime stance

Sans-io per ADR 0002. Pure data + pure parser + pure renderer.
`Send + Sync + 'static` at the public surface. Deps: `erly-symbols`,
`erly-etf`, `thiserror` (consistent with sister format crates).
No `unsafe`, no panics on user input, no logging.

## Open questions

1. **`Anno` typed projections.** v0.1 carries annotations as
   `Vec<erly_etf::Term>`. A future helper `Anno::location(&self)
   -> Option<(u32, u32)>` extracts `[Line]` or `[{location, {Line,
   Col}}]` shapes. Speculative ergonomics: the raw term vec is
   the complete surface; a typed projection is sugar whose shape
   (single line vs `{Line, Col}` vs encoder-flag set) is best
   anchored by the first caller that walks annotations for a
   concrete purpose (LSP, error formatter).
2. **`Cerl` as a sum type vs trait object.** All cerl trees share
   `anno`. A common trait `pub trait Cerlish { fn anno(&self) ->
   &Anno; }` would let callers walk annotations generically.
   v0.1 ships the sum and a `Cerl::anno(&self) -> &Anno` accessor;
   a trait layer is speculative ergonomics on the complete
   accessor until a caller profile shows a use case the accessor
   does not cover.
3. **Lifter follow-on shape and text-parser landing.** When
   `erly-erl-ast-lift` (or whatever the lifter is named) lands,
   it likely sits at layer 4 (depends on erly-erl-ast and
   erly-core-erlang). The text parser for `.core` files is a
   separate and independent follow-on. Both are out of domain for
   this crate (see above); each ships as its own focused crate
   with its own scope doc when the work is budgeted.

## Notes on design choices

- **Single `Cerl` enum vs separate Expression / Pattern types.**
  cerl itself uses a single category; the same syntactic node
  appears in expression, pattern, and guard contexts depending
  on position. Splitting in Rust would force callers to do
  conversions at every position-changing boundary, and would
  diverge from the canonical reference. We mirror cerl: one
  `Cerl` enum, context determined by position.
- **One entry point at v0.1 (`from_term`); `from_source_bytes`
  deferred.** Mirror of erly-app-resource convention reactivates
  when the text parser lands. ETF is the natural input from
  `compile:forms(_, [to_core, binary])`; text is the natural input
  from `.core` files, and those callers are not blocked because
  `compile:file(_, [to_core, binary])` plus `from_term` covers the
  use case without a text parser.
- **Defer the lifter.** Porting `v3_core.erl` is ~5000 lines of
  delicate transformation. v0.1 is useful without it; callers
  with abstract forms either drive `compile:forms` over RPC,
  feed compiled `.beam`s through OTP's compiler-as-a-service,
  or use captured oracle outputs. The lifter is a separate
  crate's domain (see *Out of scope -> Out of domain*) with its
  own scope doc when budgeted (likely a separate crate per
  Open question 3).
- **`receive` blocks lower to primops in ETF output.** OTP's
  compiler (with `no_copt`) lowers `receive ... after` to a
  letrec + `recv_peek_message` / `recv_wait_timeout` primop
  pattern before the Core Erlang stage. `c_receive` nodes do
  not appear in the ETF output of the curated `receive_block`
  fixture. The oracle sentinel for that fixture pins the
  `Primop` + `Letrec` shape rather than `Receive`.
