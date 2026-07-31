# erly-elixir-dbgi

Status: ready
Release: v0.1
Layer: 2 (depends on `erly-symbols`, `erly-etf`; siblings
`erly-erl-ast` at the same layer per ADR 0009)

## What this crate is

The Elixir compiled-AST reader: takes a `Term` carrying the
Elixir-Dbgi payload (the `metadata` field of
`erly-beam-format::DebugInfo::Elixir { version, metadata,
specs }`) and lifts it into a typed `ElixirDbgi` value covering
module structure, function definitions, type / spec / callback
declarations, struct definitions, and module attributes as
captured by the compiler at compile time.

This crate is the Elixir counterpart of `erly-erl-ast`: same
layer, same Term-as-input pattern, same role as substrate for
analyses that want the post-macro-expansion shape of a module.
Every caller that wants more than chunk-level information out
of an Elixir BEAM enters through this crate. It sits alongside
`erly-etf` and `erly-beam-format` at layer 2 (per ADR 0009);
callers do the chunk read first and hand the `metadata` term
to us.

The crate is the BEAM-binary twin of `erly-elixir-quoted`:
both surface "what's in this Elixir module," but at different
fidelity tiers and from different inputs. `erly-elixir-dbgi`
sees the compiler's post-macro-expansion view: resolved module
names (`Elixir.A.B.C` mangled atoms), expanded macros,
canonical line metadata, full clause-by-clause definitions.
`erly-elixir-quoted` sees the source-text-fidelity view with
comments, sigils, and pre-expansion shape. A tool builder picks
the tier they need; callers wanting both can compose.

### v0.1 scope tier

Module-level and definition-level metadata is in scope:

- The module's mangled name atom (`Elixir.A.B.C`).
- The `:elixir_v1` Dbgi version atom (forward-compatible: an
  unknown version surfaces as `DbgiError::UnknownVersion`,
  preserving the raw payload for caller inspection).
- Function-flavored `:definitions` entries: name, arity, kind
  (`:def` / `:defp` / `:defmacro` / `:defmacrop`), and per-
  clause metadata (line, original source file, body as raw
  `Term`).
- Module attributes captured in `:attributes`.
- Struct definition from `:struct`.
- Type / spec / callback declarations from the sibling `specs`
  term.
- Compile options from `:compile_opts`.

Deep-typed expression / pattern / guard trees inside each
clause's body are NOT in v0.1 scope. The body surfaces as raw
`Term`; callers wanting deep traversal walk the term shape
themselves today. The Elixir expression grammar is large
(matches, pin operators, `cond`/`case`/`with` chains, module
attributes, compile-time constructs); typing it faithfully
would roughly double the crate's surface and demands its own
round-trip oracle. See the Deferred entry below.

Concrete caller: `erly-elixir-spec` (Status: ready) consumes
the raw `Spec` / `TypeDef` / `Callback` `Term`s this crate
surfaces and parses the Elixir typespec grammar (which is
Erlang absform, so it reuses `erly-erl-ast`'s type-expression
parser). More broadly this is the substrate for any analysis
wanting the post-macro-expansion shape of an Elixir module
(callgraph, HCR safety).

Caller note (corrected post-build): an earlier draft named the
Elixir *branch* reverse-mapping in `erly-cover-blocking` as the
caller this crate unblocks. That was wrong -- the
reverse-mapping (tier-A) needs *neither* this crate nor
`erly-elixir-quoted`. Elixir's `elixir_erl:debug_info(erlang_v1,
...)` conversion preserves `.ex` source lines on branch nodes (and
`erl_anno:generated` flags the synthesized `if`/`cond` arms), so
erly-cover-blocking's form-patch path already has what it needs (verified
via probe + realotp). Elixir *line* coverage likewise ships
without this crate via the same conversion. So this crate's
trigger was its real caller above (`erly-elixir-spec`,
now Status: ready), not coverage work.

References:

- `~/github/elixir-lang/elixir/lib/elixir/lib/code.ex` -- the
  canonical Elixir-side reference for compiled-AST shape.
- `~/github/elixir-lang/elixir/lib/elixir/lib/module.ex` --
  describes the module-metadata map keys (`:definitions`,
  `:attributes`, `:struct`, `:compile_opts`, ...).
- `~/github/elixir-lang/elixir/lib/elixir/src/elixir_erl.erl`
  -- the `:elixir_erl` Dbgi backend; the actual payload
  shape emitted into BEAM `Dbgi` chunks.
- `erly-beam-format::DebugInfo::Elixir` -- the upstream
  variant we consume.

## Scope (sketch -- detailed during pickup)

### Crate-wide shape (provisional)

```text
pub fn parse_module(metadata: Term, specs: Term, version: Atom)
    -> Result<ElixirDbgi, DbgiError>;

// Surfaces all 13 ModuleMap keys from elixir_module.erl:209-223, plus the
// sibling Dbgi `version` and decoded declarations from the sibling `specs`
// term.
pub struct ElixirDbgi {
    pub module: Atom,              // e.g. Elixir.A.B.C
    pub version: Atom,             // :elixir_v1
    pub definitions: Vec<Definition>,
    pub attributes: Vec<Attribute>,
    pub struct_def: Option<StructDef>,
    pub specs: Vec<Spec>,
    pub types: Vec<TypeDef>,
    pub callbacks: Vec<Callback>,
    pub compile_opts: Term,
    // Additional ModuleMap keys (elixir_module.erl:212-222):
    pub anno: Term,                // erl_anno opaque; raw term
    pub file: Option<String>,      // absolute source file path
    pub relative_file: Option<String>,
    pub deprecated: Vec<DeprecatedEntry>,
    pub defines_behaviour: bool,
    pub impls: Vec<Term>,          // 7-tuple items; complex shape, raw
    pub after_verify: Vec<AfterVerifyEntry>,
    pub unreachable: Vec<FunArity>,
}

pub struct DeprecatedEntry {
    pub name: Atom,
    pub arity: u32,
    pub reason: String,
}

pub struct AfterVerifyEntry {
    pub module: Atom,
    pub function: Atom,
}

pub struct FunArity {
    pub name: Atom,
    pub arity: u32,
}

pub struct Definition {
    pub name: Atom,
    pub arity: u32,
    pub kind: DefinitionKind,
    pub clauses: Vec<Clause>,
    pub line: Option<u32>,         // None for generated code
    pub source_file: Option<String>,
}

pub enum DefinitionKind {
    Def,
    Defp,
    Defmacro,
    Defmacrop,
}

pub struct Clause {
    /// Argument patterns as raw Term (v0.1 does NOT type these).
    pub args: Term,
    /// Guard sequences as raw Term.
    pub guards: Term,
    /// Body expression as raw Term.
    pub body: Term,
    pub line: Option<u32>,         // None for generated code
}

pub struct Attribute {
    pub name: Atom,
    pub value: Term,
    // No per-attribute line: Elixir's Dbgi attributes map stores {name, value}
    // pairs without line annotations at this level.
}

pub struct StructDef {
    pub fields: Vec<StructField>,
    pub enforce_keys: Vec<Atom>,
}

pub struct StructField {
    pub name: Atom,
    pub default: Term,
}

pub struct Spec {
    pub name: Atom,
    pub arity: u32,
    pub spec: Term,                // typed-grammar parse deferred
    pub line: u32,
}

pub struct TypeDef {
    pub name: Atom,
    pub arity: u32,
    pub vars: Vec<Atom>,              // declaration-order type params; vars.len() == arity
    pub visibility: TypeVisibility,   // Type | Typep | Opaque
    pub definition: Term,
    pub line: u32,
}

pub struct Callback {
    pub name: Atom,
    pub arity: u32,
    pub spec: Term,
    // true for @macrocallback, false for @callback. Derived from the name:
    // Elixir compiles @macrocallback to a :callback absform with the MACRO-
    // macro-mangling prefix (and arity+1 for __CALLER__); there is no
    // :macrocallback debug-info kind. MACRO- is not valid identifier syntax,
    // so detection is unambiguous. name/arity are surfaced verbatim
    // (MACRO-transform, 2) -- no demangling at this tier.
    pub is_macro: bool,
    // Set by cross-referencing optional_callbacks attribute forms
    // (elixir_erl.erl:484-487: {attribute, Line, optional_callbacks, [{N,A}]}).
    pub is_optional: bool,
    pub line: u32,
}

pub enum DbgiError {
    UnknownVersion { version: Atom, raw: Box<Term> },
    UnexpectedShape { reason: &'static str, payload: TermDescription },
    MissingKey { key: &'static str },
    InvalidUtf8 { context: &'static str, source: std::str::Utf8Error },
}
```

`Atom`, `Term`, `TermDescription` are
`erly_symbols::Atom`, `erly_etf::Term`,
`erly_etf::TermDescription`. `InvalidUtf8` preserves the typed
`Utf8Error` source (resilience: never stringify a typed source
at the format boundary).

### Re-exports

```text
pub use erly_etf::Term;
pub use erly_symbols::Atom;
```

`ElixirDbgi::impls` and the sibling raw-metadata fields hand back
`Term`s, and every function / behaviour name in the decoded metadata is
an `Atom`. Both are nameable from this crate's root, alongside the
`TermDescription` re-export already there, so a caller reading the
decoded chunk needs no direct dependency on `erly-etf` or
`erly-symbols`.

### Error handling

Format-crate-tier resilience: malformed metadata surfaces typed
errors (`DbgiError`), not panics. Per the resilience discipline
in AGENTS.md: never fabricate typed values from untyped ones;
unknown shapes get a `TermDescription` for diagnostic. The
silent-Nil-substitution pattern (from prior-art analysers) for
unrecognised forms is explicitly REJECTED here -- the erly
toolbox philosophy is "fail loud on unexpected shapes."
This pattern was documented as a known brittleness in prior art. A future
expression-typing sibling crate can offer a richer recovery
posture; this one is honest about decode failures.

### Behavioural guarantees (provisional)

Detailed during pickup. Headline guarantees:

1. **Closed `DefinitionKind` set.** Only the four Elixir-
   recognised definition kinds produce records.
2. **Unknown version forward-compatible.** A `:elixir_v2` (or
   any unrecognised version atom) surfaces as
   `DbgiError::UnknownVersion` carrying the raw payload, not a
   panic.
3. **Module-mangled names verbatim.** The module atom is what
   the compiler emitted (`Elixir.A.B.C`); no demangling at
   this tier (callers compose the source-text view via
   `erly-elixir-quoted` if they want it).
4. **Bodies as raw Term.** Per the v0.1 tier; deep typing
   earns its place in a sibling crate.

## Out of scope

### Out of domain

- **Macro expansion.** The compiler has already expanded
  macros by the time the Dbgi chunk is written; this crate
  reads what's there. Capturing pre-expansion source is
  erly-elixir-quoted's domain.
- **Module-name demangling.** The compiler-emitted atom
  (`Elixir.A.B.C`) is what we surface; converting back to
  source dotted-path form is caller-side work.
- **Cross-module resolution.** `import` / `alias` / `use` /
  `require` semantics are reflected in the compiled output's
  resolved-name shape, but this crate does not synthesise a
  "what was imported" view -- callers read attributes /
  specs / definitions and compose.
- **Type-grammar typed parsing.** `Spec`, `TypeDef`, and
  `Callback` carry raw `Term` for their spec / definition
  fields. Typed parsing of those terms lives in the sibling
  `erly-elixir-spec` (Status: ready).
- **Salsa, async, logging.** Sans-io per ADR 0002.

### Deferred (with engineering reason)

- **Deep expression typing.** Typed AST for clause bodies
  (expressions, patterns, guards). *Engineering reason:* the
  Elixir expression grammar is large enough to warrant its
  own crate with its own scope doc and oracle, mirroring the
  `erly-elixir-spec` split for typespec parsing. v0.1 surfaces
  bodies as raw `Term`, which is a functional substrate
  (consumed by `erly-elixir-spec` and walkable by callers
  directly). A sibling `erly-elixir-expr` crate can layer
  typed parsing on top without changing this crate's surface.
- **`:elixir_v2`+ schema support** -- *Engineering reason:*
  forward-compat via `UnknownVersion` is sufficient until a
  schema change ships. Earns its place then with regenerated
  fixtures and an explicit schema diff.
- **`Module.put_attribute/3` post-expansion attribute
  rewriting** -- the compiler may rewrite `@doc` etc. at
  compile time; we surface what the Dbgi chunk records, which
  is the final state. Callers wanting the original source-
  written attribute use erly-exdoc.

## Test strategy

- **Unit tests** (`tests/unit.rs`, 46 tests): per-shape decode
  and per-`DbgiError`-variant negative paths.
- **Real-fixture tests** (`tests/fixture_beam.rs`, 11 tests):
  per-fixture `.beam` parsing assertions against committed
  Elixir-compiled fixtures under `tests/fixtures/`.
- **Differential oracle** (`tests/elixir_dbgi_oracle.rs`, 1
  test): ADR 0008 oracle against `tests/fixtures/
  elixir_dbgi_oracle.toml`, generated via
  `cargo xtask gen-elixir-dbgi-oracle`.

## Definition of done for v0.1

- `ElixirDbgi`, `Definition`, `Clause`, `Attribute`,
  `StructDef`, `StructField`, `Spec`, `TypeDef`, `Callback`,
  `DefinitionKind`, `TypeVisibility`, `DbgiError` types as
  sketched.
- `parse_module(metadata: Term, specs: Term, version: Atom) -> Result<...>`
  entry point.
- `probe(metadata: &Term) -> bool` per ADR 0018, returning
  true when the metadata looks like an Elixir-Dbgi map (has
  `:definitions` key, etc.).
- Unit tests cover the documented behavioural guarantees,
  per-shape decode, per-error-variant negative tests, and
  forward-compatibility (unknown version) behaviour.
- Real-fixture tests against committed `.beam` files
  produced from hand-rolled `.ex` sources. Fixtures live
  under `tests/fixtures/` with both the `.ex` source and the
  compiled `.beam` (regenerated via xtask). The xtask uses
  the `mise.toml`-pinned Elixir to keep regeneration
  reproducible.
- **Differential oracle (ADR 0008).** Format-crate tier: an
  `oracle.toml` generated by `cargo xtask gen-elixir-dbgi-
  oracle` invoking the pinned Elixir to compile fixtures and
  emit ground-truth shapes for comparison. Same pattern as
  erly-erl-ast's oracle.
- Layer 2 entry in `crates/xtask/src/main.rs::layer_map`.
- All five workspace gates green; `check-fixtures-compile`
  green; `check-roadmap-status` green.

## Trust model

Format-crate tier: inputs are user-supplied bytes from the
user's own toolchain. Decode errors surface as typed
`DbgiError`. No DoS hardening beyond what `erly-etf`'s
existing caps provide.

## Performance budget

- **Workload.** Per-module. Elixir Dbgi payloads typically
  10-100 KB compressed, decompressed by `erly-beam-format`
  before reaching us.
- **Budget.** Linear in the metadata term size. Dominated by
  Term walking; no quadratic structure. Binary strings validate
  borrowed bytes before allocating their owned result. Top-level
  metadata values move out of the owned map pair list, including
  the complete definitions tree, rather than being deep-cloned
  before decoding. Each struct field descriptor extracts its
  name, default, and required flag in one pair traversal.
  Exported-type and optional-callback indexes reuse Arc-backed
  atoms rather than allocating copied string keys.
- **Benchmarks.** Deferred per ADR 0015. Trigger is a
  workload that processes hundreds of modules per second.

## Runtime stance

`Send + Sync + 'static`; sans-io per ADR 0002. Public surface
depends on `erly-symbols` for `Atom` and `erly-etf`
for `Term` / `TermDescription`.

## Open questions

1. **Typed-grammar parsing for `Spec` / `TypeDef` / `Callback`
   lives in a sibling crate `erly-elixir-spec`, not here.**
   *Default decided.* Erlang has erly-spec as a sibling of
   erly-erl-ast for the same reason: the type grammar is large
   enough to warrant its own crate with its own scope doc and
   its own oracle. Bundling it into erly-elixir-dbgi would
   conflate "decode the Dbgi metadata shape" with "parse the
   Elixir typespec mini-grammar." erly-elixir-dbgi surfaces
   `Spec.spec`, `TypeDef.definition`, `Callback.spec` as raw
   `Term`; erly-elixir-spec (Status: ready) consumes those terms
   and produces typed parses. Revisit only if the Elixir
   typespec parser turns out to be small enough (< ~500 LOC)
   to bundle cleanly *and* a caller surfaces the need for
   them together.
2. **Pickup order: `erly-elixir-quoted` first, then this
   crate.** *Default decided.* quoted-first because: (a) it
   is lighter (structural scanner over tree-sitter output, no
   typed expression tree, no oracle); (b) it validates the
   structural-scanner pattern under pinned-toolchain fixture-
   compile; (c) it ships as a single-commit buildout shape;
   (d) caller pressure for the dbgi side (callgraph, HCR
   safety) does not have a forcing function yet -- those
   crates are not next on the roadmap. Revisit only if a
   concrete dbgi caller surfaces before quoted lands.
3. **Silent-Nil-substitution -- rejected and
   documented in `docs/by-design.md`.** Reasoning is captured
   there ("Why does `erly-elixir-dbgi` reject the silent-Nil
   substitution pattern?"); the short version is
   that an analyser can own its downstream rules,
   while erly is a toolbox whose callers we cannot see.
   This Open Question is resolved -- the entry stays as an
   audit trail.

## Notes on design choices

- **Sibling of erly-erl-ast, not a fork.** Same layer, same
  Term-input pattern. The shapes diverge per language because
  Elixir's compiled debug info has a structure distinct from
  Erlang's abstract-format form list.
- **Module-level + definition-level scope for v0.1.**
  Following the erly-erl-ast precedent would put us at deep-
  typed AST scope (~ thousands of LOC). The toolbox-
  philosophy bar argues we ship a smaller, complete v0.1 and
  let a sibling expression crate earn its place later.
- **Raw Term in clause bodies.** Honest about what's there
  without committing to a typed expression enum. Callers
  that want typed traversal walk the Term shape themselves
  (which is fine -- `erly-etf::Term` is well-typed and
  ergonomic to walk).
- **Differential oracle required.** Per ADR 0008, format-
  crate tier demands a differential oracle. This crate is
  format-crate-shaped (Term -> typed value with decoder bias
  risk). No view-crate inheritance carve-out applies.
- **`version` is a separate `parse_module` parameter, not
  derived from `metadata`.** In `erly_beam_format::DebugInfo::
  Elixir { version, metadata, specs }`, `version` is a sibling
  field of `metadata`, not a key inside it. Threading it
  explicitly keeps the caller contract honest and avoids re-
  deriving a value that is already available at the call site.
- **No shared identity type with erly-elixir-quoted.** The
  source-text crate's `ModuleName { parts: Vec<String> }`
  and this crate's compiler-mangled `Atom` are
  legitimately different. Forcing a shared shape creates
  conversion noise. Callers that want both compose
  themselves.
