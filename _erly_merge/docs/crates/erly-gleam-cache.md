# erly-gleam-cache

Status: ready
Release: v0.1
Layer: 2 (no workspace dependencies; std + `capnp` + `thiserror`)

## What this crate is

A reader for Gleam's per-module type cache file
(`build/<target>/<package>/_gleam_artefacts/<mod>.cache`). The
file is Cap'n Proto-encoded with packed framing; the schema is
defined in the Gleam compiler at `compiler-core/schema.capnp` and
ships unchanged with each Gleam release. The cache contains the
public type signatures, constructor shapes, module references,
and source-location metadata Gleam needs to type-check downstream
modules without re-reading their `.gleam` source.

Tool builders reach for this crate when they need any of:

- Cross-package type lookup without parsing Gleam source.
- Cross-language analysis where a Gleam module's signature is
  one input among Erlang/Elixir peers (the type cache is the
  authoritative source for what Gleam exports).
- Documentation generation, signature-aware refactoring, LSP
  hover/completion services, or static analyzers that want
  type-system shape without running the Gleam compiler.

The output is a typed `ModuleInterface` value modelling the
`Module` struct from `schema.capnp`. Callers read fields
directly; the crate does no further interpretation (in particular,
no compile-time type unification, no link-edge resolution, no
HM type-system inference).

The Gleam compiler reads its own caches via the same
`schema.capnp`; this crate is the read-only Rust mirror of that
operation. Cap'n Proto's wire shape changes only with explicit
schema migrations (Gleam's `requiredVersion` field is the floor),
which is how the schema-version handshake stays honest across
toolchains.

Reference: `~/github/gleam-lang/gleam/compiler-core/schema.capnp`
(canonical schema, vendored verbatim into this crate),
`~/github/gleam-lang/gleam/compiler-core/src/metadata/module_decoder.rs`
(Gleam's own decoder, the load-bearing semantic reference for what
each field means), `~/github/gleam-lang/gleam/compiler-core/src/metadata/module_encoder.rs`
(the writer side, useful when reading cache files raises a "what
is this field for" question). Treat the Gleam compiler as the
authority; do not infer field semantics from the schema name alone.

This crate is **not** a Gleam type-checker. It surfaces the cache's
declared shape; downstream callers (a future `erly-types`-shaped
crate, a HM unifier, a callgraph builder) interpret that shape.

## Scope

Single crate exposing one entry point, a typed `ModuleInterface`
value with fourteen typed fields (matching the cache's `Module`
struct), supporting types for the cache's nested shapes, and a
typed error type for malformed input.

### Input shape

```text
pub const SCHEMA_FLOOR: Version;
pub fn probe(bytes: &[u8]) -> bool;
pub fn parse(bytes: &[u8]) -> Result<ModuleInterface, GleamCacheError>;
```

`SCHEMA_FLOOR` is the vendored minimum Gleam schema version this crate
understands (matching the pinned Gleam release in `mise.toml`). Callers
can inspect it to determine compatibility before calling `parse`; it is
also the value the `UnsupportedVersion { crate_schema: SCHEMA_FLOOR, ... }`
error variant carries when a cache's `required_version` exceeds the floor.

`probe` returns `true` if `bytes` look like a Gleam `.cache` file.
Decodes the first Cap'n Proto packed group (the two-word message header)
and checks: (1) segment count is 1 or 2 (the values observed in real
caches); (2) segment 0 word count is nonzero and plausible given the
file's packed size. Callers run this probe after all other binary-format
probes -- Cap'n Proto packed has no unique magic byte. Never panics; no
allocation. Per ADR 0018.

`parse` accepts the raw bytes of a `.cache` file. The function
decodes the packed Cap'n Proto framing, validates the schema
version, and walks the message into owned native Rust types.

The crate does **not** offer borrowed-from-input decoding; Cap'n
Proto packed framing is destructured during the unpack step, so
borrowing into the input slice is not meaningful. The decoded
value is owned and `Send + Sync + 'static`.

### Output shape

```text
pub struct ModuleInterface {
    /// Module name, e.g. `"gleam/option"`. The cache stores the
    /// Gleam-side path with `/` separators; callers that need
    /// the BEAM-side `gleam@option` form perform the canonical
    /// rewrite themselves.
    pub name: String,

    /// Package name as declared in `gleam.toml`.
    pub package: String,

    /// Path to the source `.gleam` file relative to the project
    /// root. Useful for span -> file resolution.
    pub src_path: String,

    /// Whether this is a Gleam-internal module (`pub @internal`).
    /// Affects publicity rules across packages.
    pub is_internal: bool,

    /// Whether this module's source contains any `echo` calls.
    /// Gleam tooling uses this for the build-step "echo present"
    /// warning; surfaced verbatim.
    pub contains_echo: bool,

    /// Minimum Gleam version required to read this cache. The
    /// parser rejects caches whose `required_version` exceeds the
    /// schema-floor compiled into this crate (see schema-version
    /// section below).
    pub required_version: Version,

    /// Per-byte-offset line-number index. Used to map source
    /// spans (carried in `Type::App`, `ValueVariant::ModuleFn`,
    /// etc.) back to (line, column) pairs.
    pub line_numbers: LineNumbers,

    /// Documentation strings extracted from the source's module
    /// header. Order is preserved; one entry per `////` line.
    pub documentation: Vec<String>,

    /// Type constructors declared in the module. Keyed by type
    /// name (e.g. `"Option"`, `"Result"`).
    pub types: BTreeMap<String, TypeConstructor>,

    /// Type aliases declared in the module. Keyed by alias name.
    pub type_aliases: BTreeMap<String, TypeAliasConstructor>,

    /// Variants for each algebraic data type. Keyed by type name;
    /// values list the `TypeValueConstructor`s for that type's
    /// variants (e.g. `Some`, `None` for `Option(a)`).
    pub types_constructors: BTreeMap<String, TypesVariantConstructors>,

    /// Values declared in the module: functions, module-level
    /// constants, record constructors. Keyed by value name.
    pub values: BTreeMap<String, ValueConstructor>,

    /// Record-field accessors. Keyed by type name; values map the
    /// type's accessors plus any variant-specific or positional
    /// access patterns.
    pub accessors: BTreeMap<String, AccessorsMap>,

    /// Cross-module imports, value references, and type references.
    /// The compiler uses these for incremental rebuild-graph
    /// invalidation; tool builders use them for callgraph and
    /// import-graph construction.
    pub references: References,
}

pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

pub struct LineNumbers {
    /// Byte offsets at which each line starts, including line 1
    /// at offset 0.
    pub line_starts: Vec<u32>,
    /// Source length in bytes.
    pub length: u32,
    /// Per-character UTF-8 / UTF-16 length mapping. Required to
    /// translate column counts between encodings (Gleam uses
    /// UTF-8 internally; LSP wants UTF-16).
    pub mapping: Vec<Character>,
}

pub struct Character {
    pub byte_index: u64,
    pub length_utf8: u8,
    pub length_utf16: u8,
}

pub struct SrcSpan {
    pub start: u32,
    pub end: u32,
}

pub enum Publicity {
    Public,
    Private,
    /// `@internal` annotation. Carries the optional source span
    /// of the annotation when present.
    Internal { span: Option<SrcSpan> },
}

pub enum Type {
    /// Saturated type application: `Result(Int, Error)` is
    /// `App { name: "Result", module: "gleam", arguments: [Int, Error], ... }`.
    App {
        name: String,
        module: String,
        package: String,
        arguments: Vec<Type>,
        inferred_variant: InferredVariant,
        publicity: Publicity,
    },
    /// Function type: `fn(Int, String) -> Bool`.
    Fn {
        arguments: Vec<Type>,
        return_: Box<Type>,
    },
    /// Type variable carrying the compiler's interned id. Distinct
    /// `Var` values with the same id refer to the same type.
    Var { id: u64 },
    /// Tuple type.
    Tuple { elements: Vec<Type> },
}

pub enum InferredVariant {
    /// The compiler did not pin a specific variant; the App is
    /// "any variant of this type".
    Unknown,
    /// The compiler pinned a specific variant by its constructor
    /// index.
    Inferred(u16),
}

pub struct TypeConstructor {
    pub publicity: Publicity,
    pub module: String,
    pub type_: Type,
    pub parameters: Vec<Type>,
    pub deprecated: Option<String>,
    pub origin: SrcSpan,
    pub documentation: Option<String>,
}

pub struct TypeAliasConstructor {
    pub publicity: Publicity,
    pub module: String,
    pub type_: Type,
    pub arity: u32,
    pub deprecation: Option<String>,
    pub documentation: Option<String>,
    pub origin: SrcSpan,
    pub parameters: Vec<Type>,
}

pub struct TypesVariantConstructors {
    pub variants: Vec<TypeValueConstructor>,
    pub type_parameters_ids: Vec<u16>,
    pub opaque: bool,
}

pub struct TypeValueConstructor {
    pub name: String,
    pub parameters: Vec<TypeValueConstructorParameter>,
    pub documentation: Option<String>,
}

pub struct TypeValueConstructorParameter {
    pub type_: Type,
    /// Gleam allows `Some(value: Int)` -- a labeled constructor
    /// parameter. `None` here means positional.
    pub label: Option<String>,
    pub documentation: Option<String>,
}

pub struct ValueConstructor {
    pub publicity: Publicity,
    pub type_: Type,
    pub variant: ValueVariant,
    pub deprecated: Option<String>,
}

pub enum ValueVariant {
    /// `pub const X = ...`.
    ModuleConstant {
        literal: Constant,
        location: SrcSpan,
        module: String,
        name: String,
        documentation: Option<String>,
        implementations: Implementations,
    },
    /// `pub fn name(args) -> ret`.
    ModuleFn {
        name: String,
        field_map: Option<FieldMap>,
        module: String,
        arity: u16,
        location: SrcSpan,
        documentation: Option<String>,
        implementations: Implementations,
        external_erlang: Option<External>,
        external_javascript: Option<External>,
        purity: Purity,
    },
    /// Record constructor, e.g. `Some(value)`.
    Record {
        name: String,
        arity: u16,
        field_map: Option<FieldMap>,
        location: SrcSpan,
        module: String,
        constructors_count: u16,
        documentation: Option<String>,
        constructor_index: u16,
    },
}

pub enum Purity {
    Pure,
    TrustedPure,
    Impure,
    Unknown,
}

pub struct External {
    pub module: String,
    pub function: String,
}

pub struct Implementations {
    pub gleam: bool,
    pub uses_erlang_externals: bool,
    pub uses_javascript_externals: bool,
    pub can_run_on_erlang: bool,
    pub can_run_on_javascript: bool,
}

pub struct FieldMap {
    pub arity: u32,
    pub fields: Vec<(String, u32)>,
}

pub struct AccessorsMap {
    pub type_: Type,
    pub publicity: Publicity,
    pub shared_accessors: Vec<(String, RecordAccessor)>,
    pub variant_specific_accessors: Vec<Vec<(String, RecordAccessor)>>,
    pub positional_accessors: Vec<Vec<Type>>,
}

pub struct RecordAccessor {
    pub type_: Type,
    pub index: u16,
    pub label: String,
    pub documentation: Option<String>,
}

pub struct References {
    pub imported_modules: Vec<String>,
    pub value_references: Vec<ReferenceMap>,
    pub type_references: Vec<ReferenceMap>,
}

pub struct ReferenceMap {
    pub module: String,
    pub name: String,
    pub references: Vec<Reference>,
}

pub struct Reference {
    pub location: SrcSpan,
    pub kind: ReferenceKind,
}

pub enum ReferenceKind {
    Qualified,
    Unqualified,
    Import,
    Definition,
    Alias,
}

pub enum Constant {
    Int(String),
    Float(String),
    String(String),
    Tuple { elements: Vec<Constant>, type_: Type },
    List { elements: Vec<Constant>, type_: Type },
    Record { args: Vec<Constant>, tag: String, type_: Type },
    BitArray(Vec<BitArraySegment>),
    Var {
        module: Option<String>,
        name: String,
        type_: Type,
        constructor: Box<ValueConstructor>,
    },
    StringConcatenation { left: Box<Constant>, right: Box<Constant> },
}

pub struct BitArraySegment {
    pub value: Constant,
    pub options: Vec<BitArraySegmentOption>,
    pub type_: Type,
}

pub enum BitArraySegmentOption {
    Bytes,
    Integer,
    Float,
    Bits,
    Utf8,
    Utf16,
    Utf32,
    Utf8Codepoint,
    Utf16Codepoint,
    Utf32Codepoint,
    Signed,
    Unsigned,
    Big,
    Little,
    Native,
    Size { value: Constant, short_form: bool },
    Unit { value: u8, short_form: bool },
}
```

### Error type

```text
pub enum GleamCacheError {
    /// Cap'n Proto framing failure (truncated input, invalid
    /// header, malformed packed-encoding stream).
    Framing { detail: String },

    /// `requiredVersion` in the cache exceeds the schema floor
    /// this crate vendors. The cache was written by a Gleam
    /// release whose schema this crate does not yet understand.
    UnsupportedVersion {
        cache_required: Version,
        crate_schema: Version,
    },

    /// A field declared `Text` in the schema decoded as
    /// non-UTF-8 bytes. Gleam itself rejects non-UTF-8 source,
    /// so this is a corruption indicator.
    InvalidUtf8 { field: &'static str, detail: String },

    /// A union variant in the schema is unset or carries an
    /// out-of-range tag. Surfaces the schema field so a debugging
    /// caller can correlate against `schema.capnp`.
    InvalidUnion { schema_node: &'static str },
}
```

`GleamCacheError` implements `std::error::Error` and `Display`.

### Schema version handling

The crate vendors `schema.capnp` from the pinned Gleam release
(`mise.toml` -> Gleam version). The vendored copy lives at
`crates/erly-gleam-cache/src/cache_schema/schema.capnp`. The
generated Rust bindings are committed alongside the schema as
`src/cache_schema/schema_capnp.rs`; we do not run `capnpc` at
build time, matching gleam-core's own convention.

Two version concepts are distinct:

- **Vendored schema version**: the Gleam release we pinned.
  This is a constant baked into the crate.
- **Cache `required_version`**: the field every cache carries.
  Gleam's encoder writes the *minimum* Gleam version that can
  read the cache. If a cache's `required_version` is higher than
  the vendored schema's version, the wire shape may have moved
  out from under us; surface as `GleamCacheError::UnsupportedVersion`.

Caches written by Gleam releases newer than the vendored schema
parse if the schema's wire shape has not changed (Cap'n Proto's
forward-compat rules apply). Caches that demand a higher
`required_version` than the vendored schema understands are
explicitly rejected.

When the pinned Gleam version bumps in `mise.toml`, the crate's
`schema.capnp` is regenerated by re-vendoring from
`~/github/gleam-lang/gleam/compiler-core/schema.capnp` at the
matching tag. A scope-doc note records the bump; differential
fixtures regenerate against the new version.

## Out of scope

### Out of domain

- **Type unification, subtyping, or HM inference.** This crate
  surfaces the cache's declared types; reasoning about them is
  the job of a typing crate (notional `erly-gleam-types` or
  `erly-types`).
- **Cross-package or cross-language type linking.** A caller
  that wants `gleam/result.Result(a, b)` resolved into a
  cross-package type identity does that resolution itself by
  cross-referencing `package`, `module`, and `name`.
- **Cache writing.** The Gleam compiler writes caches; we do
  not. A round-trip property (parse + re-encode == same bytes)
  is not meaningful here because Cap'n Proto packed framing has
  multiple valid encodings of the same logical value, and only
  the compiler's encoder is the authority.
- **Mutable / incremental decoding.** The parser is sans-io and
  builds an owned value tree. Streaming decoders, partial
  decoders, and salsa-cached decoders live in adapter crates.
- **Build-cache discovery and project-layout walking.** Where
  the `_gleam_artefacts/` directory lives, which target
  subdirectory applies, and how to enumerate caches across a
  project belong in `erly-project`.
- **Bit-array shortForm interpretation.** Cap'n Proto's
  `BitArraySegmentOption.unit.shortForm` and `size.shortForm`
  bools are surfaced verbatim. The semantic interpretation
  (`shortForm` selects between two valid Gleam syntaxes for the
  same bit-array option) belongs in a presentation layer above
  this crate; the crate carries the raw bool faithfully and
  leaves the canonical-form decision to the caller.

### Speculative ergonomics (ship when a caller anchors the shape)

These are sugar layered on an already-complete typed surface,
not domain-completeness gaps. Per `scope-and-completeness.md`,
"no caller yet" is a valid reason to wait for speculative
ergonomics: the functional surface is complete without them.

- **Constants-graph visitor.** `ValueVariant::ModuleConstant::literal`
  carries the full `Constant` AST including nested record /
  list / bit-array literals. v0.1 surfaces the recursive
  shape as declared; a caller that wants "all constants in the
  cache, flattened" walks the tree today. A pre-built visitor
  (`iter_constants(&ModuleInterface) -> impl Iterator<Item = ...>`)
  is convenience layered on the complete surface. Its exact
  shape (depth-first vs breadth-first, what to yield for the
  `Constant::Var.constructor` sub-tree) is unanchored until a
  caller surfaces a concrete analysis workload.
- **`inferred_variant` resolver.** The
  `Type::App.inferred_variant` field carries an
  `InferredVariant::Inferred(u16)` index meaningful only when
  cross-referenced against the type's
  `TypesVariantConstructors`. v0.1 surfaces the index as
  declared; a `resolve_variant(&ModuleInterface, &Type) ->
  Option<&TypeValueConstructor>` helper would index into the
  constructors map. The index alone is a complete surface; the
  helper is sugar whose argument shape (borrow `ModuleInterface`
  vs a pre-indexed lookup table) wants a real caller before
  picking.

## Definition of done for v0.1

- `ModuleInterface` and supporting types implemented exactly
  matching `schema.capnp`'s `Module` struct (field names
  rust-cased, semantics preserved).
- `parse(&[u8]) -> Result<ModuleInterface, GleamCacheError>`
  implemented. Total over input bytes (never panics on user
  input).
- All four `GleamCacheError` variants covered by unit tests. `Framing`,
  `UnsupportedVersion`, and `InvalidUtf8` are triggered through `parse`;
  `InvalidUnion` is construct-only because it requires an out-of-schema
  Cap'n Proto union discriminant that the real-fixture corpus does not carry.
- `schema.capnp` vendored from the pinned Gleam release; the
  generated `schema_capnp.rs` is committed alongside the schema.
- Real-fixture corpus: at minimum five committed `.cache`
  fixtures under `crates/erly-gleam-cache/tests/fixtures/`, each
  exercising different cache features:
  - `gleam_stdlib_option.cache` (the `Option(a)` type; library
    package; opaque variants; `Public` publicity).
  - `gleam_stdlib_result.cache` (`Result(a, b)`; multiple type
    parameters; multi-variant constructor).
  - A user-package module exercising `external_erlang` and
    `external_javascript` bindings (e.g. via a shim project).
  - A user-package module exercising `pub @internal` types.
  - A user-package module with module constants and record
    accessors (covers `ModuleConstant`, `Record`, `AccessorsMap`).
  Fixtures regenerate via `cargo xtask gen-gleam-cache-fixtures`.
- Per-fixture structural assertion test: each parsed
  `ModuleInterface` is asserted against expected name, package,
  type-count, value-count, and a signature-shape assertion for
  one representative item per fixture.
- Round-trip property test: parsed `ModuleInterface` equals the
  parsed result of re-parsing the same input bytes (i.e.
  determinism: same bytes -> same struct).
- Layer 2 entry in `crates/xtask/src/main.rs::layer_map`. All
  five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are user-supplied `.cache` bytes from the user's own
Gleam toolchain. Same-access caveat applies. The parser fails
clean on truncation, malformed framing, and version-floor
mismatch. ADR's foundation-tier trust posture: caps fail clean
on corrupt input but are not tuned to defeat attackers.

The Cap'n Proto layer enforces its own internal limits (default
traversal limit, nesting limits) via the underlying `capnp`
crate; we accept those defaults and surface failures as
`GleamCacheError::Framing`. Tuning the limits up or down is a
follow-on knob if a real fixture exposes a non-default need.

## Performance budget

- Workload: per-`.cache`-file. A typical Gleam project has tens
  of cache files; loading all of them at project-open time is
  the realistic upper bound. Each file is a few KB to a few
  hundred KB.
- Budget: under 5 milliseconds per `parse` call for typical
  cache files (gleam-stdlib's largest module). Cap'n Proto
  packed-decode is the dominant cost; the field-walk into
  owned types is allocation-heavy but not algorithmic.
- Benchmarks: not earned at v0.1. Same posture as the phase-7.5
  view crates: measurement comes when a caller surfaces a
  workload the budget needs to be defended against.

## Test strategy

- **Unit tests.** Per-error-variant tests with hand-constructed
  invalid inputs (truncated framing, fabricated unsupported
  version, deliberately corrupt UTF-8 in a known field). `Framing`,
  `UnsupportedVersion`, and `InvalidUtf8` are parse-path reachable;
  `InvalidUnion` is covered as a construct-only error variant because
  triggering it requires an out-of-schema Cap'n Proto union discriminant.
- **Real fixtures.** Five committed `.cache` files exercising
  the documented feature axes. Each fixture has a structural
  assertion test pinning the expected name, type count, value
  count, and one representative item's signature shape.
- **Determinism property test.** For each fixture, `parse(bytes)
  == parse(bytes)` is asserted to pin against incidental order
  drift (BTreeMap ordering, `Vec` ordering preserved).
- **No traditional differential oracle.** Per ADR 0008, format
  crates carry an oracle. Here the only "other implementation"
  is Gleam itself, which writes (not reads) caches. The
  read-side discipline is therefore: real fixtures generated by
  the pinned Gleam compiler, with structural assertions that
  match what we know Gleam wrote. The `gen-gleam-cache-fixtures`
  xtask is the regeneration entry point; bumping the pinned
  Gleam version is the trigger for regeneration. A section in
  `docs/by-design.md` records the rationale.
- **ADR 0018 probe tests.** `tests/probe.rs` (16 tests):
  positive cases for each of the five committed `.cache`
  fixtures; negative cases for 11 foreign formats (halt-log,
  DETS, BEAM IFF, ETF terms, cprof ETF, msacc ETF, eprof
  text, boot script, crash dump, ETS snapshot, empty bytes).
- **No fuzz target.** Cap'n Proto's `capnp` crate fuzzes its
  own decoder upstream; the field-walk we add on top is
  bounded by the schema's structural shape.

## Runtime stance

Sans-io per ADR 0002. Pure data + pure parser. `Send + Sync +
'static` at the public surface. Std-only plus the `capnp` crate
(the Cap'n Proto Rust runtime that `gleam-core` itself uses) and
`thiserror` (consistent with sister format crates). No
workspace deps: cache fields are Gleam-internal identifiers
(module paths as strings, type-variable IDs as integers, source
locations as byte offsets) that do not map onto `erly-symbols`'
BEAM-side identity types. A future `ModuleRef::from_gleam_cache_name`
smart constructor (Open question 2) is where erly-symbols enters
this surface, when a caller drives the need. No `unsafe`, no
panics on user input.

## Open questions

1. **Schema-version rebase cadence.** `schema.capnp` is vendored
   verbatim. Bumping the pinned Gleam version in `mise.toml`
   triggers a re-vendor; the vendor step is mechanical (copy
   the file, regenerate fixtures). Whether the vendor step
   warrants its own xtask command (`gen-gleam-cache-schema`) is
   a follow-on decision when the second bump happens.
2. **`ModuleRef` vs raw `String`.** The cache stores module names
   as strings (`"gleam/option"`); `erly-symbols::ModuleRef` is
   the toolbox's cross-language identity type. v0.1 carries
   raw `String`s because cache-internal name strings include
   transformations (e.g. `package` is separate, `name` may be
   `"a/b"` rather than `"a@b"`) that `ModuleRef`'s constructors
   would have to learn. A `ModuleRef::from_gleam_cache_name(&str)`
   smart constructor lands when a caller needs the canonical
   form.
3. **`Constant::Var.constructor` recursion.** The schema's
   `Constant::Var` carries a nested `ValueConstructor`, which in
   turn references types and (transitively) constants. The
   recursion is bounded by the input file but may inflate
   memory unexpectedly for synthetic inputs. v0.1 accepts the
   default `capnp` traversal limit; a benchmark earns its place
   if a real fixture pushes against it.

## Notes on design choices

Three load-bearing decisions:

- **Vendor `schema.capnp` rather than depend on `gleam-core`.**
  `gleam-core` is the compiler crate; pulling it in as a Rust
  dep would drag the whole compiler graph into the toolbox.
  The schema is small, stable across point releases, and
  Gleam's own README explicitly notes "the compiler build does
  not depend on the Cap'n Proto compiler so the Cap'n Proto to
  Rust build step is commented out in `build.rs`." We follow
  the same convention: vendor the schema and commit the
  generated `schema_capnp.rs` alongside it. When the pinned
  Gleam version bumps in `mise.toml`, re-vendor the schema and
  regenerate the bindings manually, then commit both.
- **Owned `String` over `&str` borrowed from the input slice.**
  Cap'n Proto packed framing requires unpacking before fields
  are addressable; the unpacked buffer is internal to the
  `capnp` reader. Borrowing across the unpack is technically
  possible but tied to the reader's lifetime, which is awkward
  to expose. v0.1 builds an owned tree.
- **`BTreeMap` over `HashMap` for the keyed fields.** Order
  matters for diffing and rendering; `BTreeMap` iterates in
  sorted-key order, giving deterministic iteration across
  rebuilds. The cost (log-N lookup) is in the noise for the
  cache sizes a real Gleam project produces.
