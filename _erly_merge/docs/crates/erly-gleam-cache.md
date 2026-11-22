# erly-gleam-cache

Status: ready
Release: v0.1
Layer: 2 (no workspace crate dependencies; std + `serde` + `bitcode` + `thiserror`)

## What this crate is

A reader and writer for Gleam's per-module type cache file
(`build/<target>/<package>/_gleam_artefacts/<mod>.cache`). The
cache contains the type signatures, constructor shapes, record
accessors, module and label references, replayed warnings, and
source-location metadata Gleam needs to type-check downstream
modules without re-reading their `.gleam` source.

Tool builders reach for this crate when they need any of:

- Cross-package type lookup without parsing Gleam source.
- Cross-language analysis where a Gleam module's signature is
  one input among Erlang/Elixir peers (the type cache is the
  authoritative source for what Gleam exports).
- Documentation generation, signature-aware refactoring, LSP
  hover/completion services, or static analyzers that want
  type-system shape without running the Gleam compiler.

The output is a typed `ModuleInterface` value mirroring the
compiler's own `gleam_core::type_::ModuleInterface`. Callers read
fields directly; the crate does no further interpretation (in
particular, no compile-time type unification, no link-edge
resolution, no HM type-system inference).

This crate is **not** a Gleam type-checker. It surfaces the
cache's declared shape; downstream callers (a future
`erly-types`-shaped crate, a HM unifier, a callgraph builder)
interpret that shape.

Reference: `compiler-core/src/metadata.rs` in the Gleam compiler
repository (`gleam-lang/gleam`), `compiler-core/src/type_.rs`
(`ModuleInterface` and the type system), `compiler-core/src/ast.rs`
and `ast/constant.rs` (the constant tree and `BinOp`),
`compiler-core/src/reference.rs` (`References` and label keys),
`compiler-core/src/type_/error.rs` (`Warning`), and `src-span`
(`SrcSpan` and `LineNumbers`). Treat the Gleam compiler as the
authority; do not infer field semantics from a field name alone.

## The wire format

Gleam 1.19.0 replaced `bincode` with `bitcode` (`serde` feature)
for `.cache` serialisation (having previously replaced Cap'n Proto
with `bincode` in 1.16.0). `compiler-core/src/metadata.rs` is:

```rust
pub fn encode(module: &ModuleInterface) -> Result<Vec<u8>, bitcode::Error> {
    bitcode::serialize(module)
}

pub fn decode(bytes: &[u8], ids: UniqueIdGenerator) -> Option<ModuleInterface> {
    match bitcode::deserialize(bytes) {
        Ok(module) => Some(remap_type_variable_ids(module, ids)),
        Err(_) => None,
    }
}
```

Two consequences drive this crate's shape.

**The encoding is positional.** `bitcode`'s serde serializer emits
packed columnar streams in field-discovery order. No struct field
name and no enum variant name reaches the wire -- only declaration
order, variant index, and value width. A decoder therefore cannot
"read the fields it cares about": it has to mirror the whole of
`ModuleInterface` and every type reachable from it, in order, or
it fails to decode or reads transposed fields. That is why
`src/types.rs` mirrors every compiler type reachable from
`ModuleInterface`, and why the `gleam-core` differential test is
load-bearing rather than decorative: two transposed same-typed
fields produce plausible values, not an error.

It also means a decode/re-encode round trip cannot be the check.
Two same-typed fields declared in the wrong order are read into
each other's slots and written back out in the mirror's own order,
reproducing the input bytes; the same holds for a permutation of
enum variants with identical payloads. The differential therefore
compares the two implementations' values by *name* -- field names
in declaration order, variant names, integer widths -- which is the
information the wire discards. See "Test strategy".

**`remap_type_variable_ids` is not part of the format.** Gleam's
`decode` runs it after `bitcode::deserialize` returns, renumbering
type variables through a fresh `UniqueIdGenerator` so ids do not
collide with the ids already live in the compiler session. It is a
post-pass over decoded data. erly surfaces the ids as written.

## Supported Gleam versions

**Gleam 1.19.2 and compatible releases in the 1.19+ `bitcode`
series.** Caches written by Gleam 1.16..=1.18 (`bincode`) or 1.15
and earlier (Cap'n Proto) use different formats and are rejected.

There is no compatibility window to maintain across those
boundaries. Gleam stamps the build directory with the compiler
version and deletes it wholesale on a mismatch --
`compiler-core/src/build/project_compiler.rs`,
`check_gleam_version`, which reads the stamp, compares against
`COMPILER_VERSION`, and calls `delete_directory` on the whole
target build path if they differ. So an older cache cannot coexist
with a 1.19 compiler: whichever compiler is installed has already
removed the other's caches. Carrying legacy decoders would mean
carrying formats nothing alive emits.

The workspace has no Gleam analogue of
`docs/stewardship/peer-otp-range.md`, and one release boundary does
not earn a stewardship doc. The policy lives here:

- The supported version is the `gleam` pin in `mise.toml` (mirrored
  in `otp-matrix.toml`), which is also the `gleam-core`
  dev-dependency tag in `Cargo.toml` and the `GLEAM_VERSION`
  constant in `crates/xtask/src/oracle/gleam_cache.rs`. Those move
  together or the build breaks, which is the intended coupling.
- `ModuleInterface` is compiler-internal and carries no stability
  guarantee. A future release may reshape it with no ceremony,
  and Gleam owes us no deprecation window.
- What a reshape looks like from here is a decode error, never
  wrong data: `bitcode::deserialize` enforces exact end-of-input,
  so any field this crate does not model leaves bytes unconsumed
  and fails `parse`. A reshape that preserved the exact columnar
  stream layout while permuting same-typed fields would evade that,
  which is the residual risk the differential test exists to cover.
- Bumping the pin means: move the version references, regenerate
  the fixture corpus, re-run the differential suite, and revisit
  this section.

## Scope

One crate exposing decode, encode, and probe entry points; a typed
`ModuleInterface` mirroring the compiler's; the supporting type
tree; and a typed error.

### Entry points

```text
pub const MAX_CACHE_BYTES: usize;
pub const MAX_PROBE_NAME_LEN: u64;

pub fn probe(bytes: &[u8]) -> bool;
pub fn parse(bytes: &[u8]) -> Result<ModuleInterface, GleamCacheError>;
pub fn encode(module: &ModuleInterface) -> Result<Vec<u8>, GleamCacheError>;
```

`parse` accepts the whole file. Gleam writes one module interface
per cache with nothing around it, and `bitcode::deserialize`
rejects leftover bytes rather than skipping them -- turning an
unmodelled trailing field into a loud failure.

`encode` is the inverse, and produces bytes the Gleam compiler
itself accepts (the differential suite round-trips through
`gleam_core`). It writes map-valued fields in sorted key order,
which Gleam's `HashMap`-backed encoder does not guarantee, so
re-encoding a cache is not guaranteed to reproduce its exact byte
sequence; it produces bytes that decode to the same interface.

`probe` returns `true` if `bytes` look like a cache. It reads the
first three fields' `bitcode` framing: a plausible `name` length,
a `name` over the Gleam module-path grammar (`/`-separated
`[a-z][a-z0-9_]*` segments), an `origin` discriminant in `0..=2`,
a plausible `package` length, a `package` over `[a-z][a-z0-9_]*`,
and enough remaining bytes to hold the rest of a minimal
`ModuleInterface`. Per ADR 0018. Never panics; no allocation.

The crate does **not** offer borrowed-from-input decoding. The
decoded value is owned and `Send + Sync + 'static`.

### Output shape

The public types are a mirror, so the authoritative description is
the rustdoc on `erly_gleam_cache::types`, which carries a
field-by-field mapping table. The shape in outline:

```text
pub struct ModuleInterface {
    pub name: String,
    pub origin: Origin,
    pub package: String,
    pub types: BTreeMap<String, TypeConstructor>,
    pub types_value_constructors: BTreeMap<String, TypeVariantConstructors>,
    pub values: BTreeMap<String, ValueConstructor>,
    pub accessors: BTreeMap<String, AccessorsMap>,
    pub line_numbers: LineNumbers,
    pub src_path: String,
    pub is_internal: bool,
    pub warnings: Vec<Warning>,
    pub minimum_required_version: Version,
    pub type_aliases: BTreeMap<String, TypeAliasConstructor>,
    pub documentation: Vec<String>,
    pub contains_echo: bool,
    pub references: References,
}
```

Field order in that block is the wire order, and is not
rearrangeable.

Modules:

- `types` -- `ModuleInterface`, the type system (`Type`,
  `TypeVar`, `TypeConstructor`, `TypeAliasConstructor`,
  `TypeVariantConstructors`, `TypeValueConstructor`,
  `TypeValueConstructorField`, `Publicity`, `Deprecation`,
  `Opaque`), values (`ValueConstructor`,
  `ValueConstructorVariant`, `Implementations`, `Purity`,
  `FieldMap`, `VariableOrigin`, `VariableSyntax`,
  `VariableDeclaration`), accessors (`AccessorsMap`,
  `RecordAccessor`), references (`References`, `Reference`,
  `ReferenceKind`, `ModuleNameReference`, `LabelKey`,
  `LabelOwner`, `LabelReference`, `LabelSyntax`,
  `LabelDefinition`), source positions (`SrcSpan`, `LineNumbers`,
  `Character`), the constant tree (`Constant`, `BinOp`, `CallArg`,
  `ImplicitCallArgOrigin`, `BitArraySegment`, `BitArrayOption`,
  `RecordBeingUpdated`, `RecordUpdateArg`, `Inferred`,
  `InvalidExpression`, `FloatValue`), and `Warning` with `Names`
  and its supporting enums.
- `bigint` -- `BigInt` and `Sign`, wire-compatible with
  `num-bigint`'s documented-stable `(i8, Vec<u32>)` serde form.
  Mirrored rather than depended on, to hold the crate at three
  dependencies. `Display` renders decimal; `to_i64` narrows when
  it fits.
- `version` -- `Version` and `Identifier`, wire-compatible with
  `hexpm`'s. Note that `hexpm::Version` serialises as a *string*,
  not a struct of integers, so `minimum_required_version` is a
  `"1.1.0"` string on the wire.

### Error type

```text
pub enum GleamCacheError {
    /// Input over `MAX_CACHE_BYTES`. Checked before any allocation.
    TooLarge { len: usize, limit: usize },

    /// Not a well-formed encoding of a module interface: truncated
    /// input, trailing unconsumed bytes, a length prefix that runs
    /// off the end, an out-of-range enum discriminant, non-UTF-8 in
    /// a string field, or a version string that does not parse.
    Decode { source: bitcode::Error },

    /// The module interface could not be encoded.
    Encode { source: bitcode::Error },
}
```

`GleamCacheError` implements `std::error::Error` and `Display`, is
`#[non_exhaustive]`, and carries the `bitcode` failure as a
`#[source]` rather than stringifying it.

`version::VersionParseError` is a separate typed error for the
standalone `Version::parse` entry point; inside `parse` it arrives
wrapped in `Decode`, because that is where serde puts a custom
deserialiser's error.

`Version::parse` accepts hexpm's grammar and no more: no leading
zeros in `major`, `minor`, `patch`, or a numeric pre-release
identifier; pre-release identifiers over `[0-9A-Za-z-]`; build
metadata over `[0-9A-Za-z.]`, non-empty, appearing once. Accepting
anything wider would give erly a `Version` that renders into a
string the Gleam compiler refuses to read back, and a leading-zero
numeric identifier would additionally round-trip as a different
string. erly is deliberately stricter than hexpm in two places,
both documented in `src/version.rs`: it does not skip surrounding
whitespace, and it does not reproduce hexpm's lexer treating `or`
and `and` as keywords wherever they appear.

### Resource bounds

Two bounds prevent a corrupt `.cache` file from triggering an
unbounded allocation:

- `parse` rejects input over `MAX_CACHE_BYTES` (64 MiB) before
  `bitcode` sees anything.
- `bitcode`'s columnar decoders (`StrDecoder`, `LengthDecoder`,
  `VariantDecoder`, `IntDecoder`) claim and unpack their backing
  buffers out of the remaining input slice (and reject sums at or
  above `HUGE_LEN` as well as zero-sized sequences above
  `ZST_LIMIT`) before constructing decoded `String`, `Vec`, or
  `BTreeMap` values, while `serde`'s `Vec` visitor caps size-hint
  pre-allocation at one mebibyte and `BTreeMap` does not
  pre-allocate from size hints. A tiny input carrying a huge
  length prefix therefore fails cleanly on EOF or length bounds
  rather than aborting the allocator. Tests pin both string and
  map length-prefix paths.

Both bounds are correctness bounds in the sense of
`docs/stewardship/resilience.md`, not security limits: real caches
are single-digit kilobytes. Nesting depth is deliberately **not**
bounded, per the same doc.

A build cache is a local file from the user's own toolchain, so
`docs/stewardship/trust-model.md`'s same-access caveat applies and
the posture is not tuned against an attacker. But that doc also
puts "the parser OOMs on a corrupt file" squarely in scope, and an
unbounded length prefix is exactly that.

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
- **Reproducing Gleam's post-decode passes.**
  `remap_type_variable_ids` renumbers type variables against a
  live compiler session's id generator. It is not part of the wire
  format and there is no session here to allocate against.
- **Mutable / incremental decoding.** The parser is sans-io and
  builds an owned value tree. Streaming decoders, partial
  decoders, and salsa-cached decoders live in adapter crates.
- **Build-cache discovery and project-layout walking.** Where
  the `_gleam_artefacts/` directory lives, which target
  subdirectory applies, and how to enumerate caches across a
  project belong in `erly-project`.
- **Bit-array `short_form` interpretation.**
  `BitArrayOption::Size::short_form` is surfaced verbatim. Which of
  two valid Gleam syntaxes to render belongs in a presentation
  layer.

### Speculative ergonomics (ship when a caller anchors the shape)

Sugar layered on an already-complete typed surface, not
domain-completeness gaps. Per `scope-and-completeness.md`, "no
caller yet" is a valid reason to wait for speculative ergonomics.

- **Constants-graph visitor.** `ValueConstructorVariant::ModuleConstant`'s
  `literal` carries the full `Constant` tree. A caller that wants
  "all constants, flattened" walks it today. The visitor's shape
  (traversal order, what to yield for the nested
  `record_constructor` sub-tree) is unanchored until a caller
  surfaces a workload.
- **`inferred_variant` resolver.** `Type::Named::inferred_variant`
  is an index into the type's `TypeVariantConstructors`. The index
  alone is a complete surface; a
  `resolve_variant(&ModuleInterface, &Type)` helper wants a real
  caller before picking its argument shape.

## Definition of done for v0.1

- `ModuleInterface` and every type reachable from it mirrored in
  wire order, verified against `gleam-core` rather than by
  inspection.
- `parse`, `encode`, and `probe` implemented and total over input
  bytes (never panic).
- `TooLarge` and `Decode` (including trailing bytes) covered by
  tests; `Encode` is unreachable for any inhabitant of
  `ModuleInterface` because every mirrored enum has well under 256
  variants, and is documented as such rather than faked.
- Allocation bounds proved by tests feeding huge string and map
  length prefixes through `parse`.
- Real-fixture corpus under `crates/erly-gleam-cache/tests/fixtures/`,
  regenerated by `cargo xtask gen-gleam-cache-fixtures`, covering:
  - `gleam_stdlib_option` -- `Option(a)`; two constructors, one
    parameterised.
  - `gleam_stdlib_result` -- `Result(a, b)` plus a higher-order
    polymorphic `map` function exercising `Type::Fn`, `Type::Var`,
    and function-argument label definitions.
  - `gleam_external` -- `@external` bindings for both targets.
  - `gleam_internal` -- `@internal` types and values.
  - `gleam_records` -- record accessors, multi-variant accessor
    sets, doc comments.
  - `gleam_constants` -- constant literals, including a multi-limb
    `BigInt`, `BinaryOperator`, and bit-array segment options.
  - `gleam_warnings` -- replayed `Warning`s.
- Differential test against `gleam-core` as a dev-dependency: a
  by-name comparison of the two decodes over every fixture, plus a
  field-by-field comparison of the scalars, plus a constructed-value
  suite covering one instance of every mirrored enum variant and
  every mirrored struct.
- Layer 2 entry in `crates/xtask/src/main.rs::layer_map`. All
  five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are `.cache` bytes from the user's own Gleam toolchain.
Same-access caveat applies. The parser fails clean on truncation,
malformed framing, oversized input, and unmodelled fields. See
"Resource bounds" above for what is bounded and why.

## Performance budget

- Workload: per-`.cache`-file. A typical Gleam project has tens
  of cache files; loading all of them at project-open time is
  the realistic upper bound. The largest fixture here is under
  10 KB; a large stdlib module is a few tens of KB.
- Budget: under 5 milliseconds per `parse` call. `bitcode`
  columnar unpacking is fast; the allocation of the owned tree
  dominates.
- Benchmarks: not earned at v0.1. Measurement comes when a caller
  surfaces a workload the budget needs defending against.

## Test strategy

- **Differential against `gleam-core`** (`tests/differential.rs`).
  The primary check. For every fixture: decode with `gleam-core`,
  decode with erly, and compare the two values **by name** --
  struct field names in declaration order, enum variant names, and
  integer widths. Then re-encode with erly, decode *that* with
  `gleam-core`, and compare again, which is what exercises the
  encoder. A field-by-field comparison of the scalars sits
  alongside so the commonest failure names the field in the
  assertion itself. `bitcode::deserialize` is called directly
  rather than `gleam_core::metadata::decode`, to skip
  `remap_type_variable_ids`.

  The comparison must be by name. Comparing re-encoded bytes -- or
  comparing two `gleam_core::ModuleInterface` values obtained
  through erly's re-encoding, which is the same thing -- is the
  identity on a positional format's characteristic bug. A mirror
  with two same-typed fields transposed reads them into each
  other's slots and writes them back in its own order, reproducing
  the input bytes; a mirror with two identically-shaped enum
  variants permuted maps wire index *i* to its *i*-th variant and
  back. Neither is visible in bytes. Both change the names.
  `tests/common/shape.rs` is the recorder, with sorted comparison
  for maps and for `HashSet` vs `BTreeSet` iteration order.

  A test in the suite pins that the recorder rejects a
  transposition and a variant permutation, so a comparison that
  silently stopped comparing could not report success forever.

- **Constructed-value differential** (`tests/constructed.rs`).
  The name comparison over the corpus only pins the variants the
  corpus produces, and the corpus cannot produce most of them (see
  "Known corpus gaps"). This suite runs the comparison the other
  way: build an erly value, encode it, decode *that* with
  `gleam-core`, compare shapes. The coverage target is one instance
  of every mirrored enum variant and every mirrored struct, which is
  what it takes to pin every name -- values beyond that add nothing,
  since field names are compared regardless of what the fields hold.

  `gleam-core` is a **dev-dependency only**, and must stay one. It
  is the whole compiler plus its docs generator (four dozen direct
  dependencies including a template engine, a markdown parser, an
  age encryption implementation, and an SPDX licence parser);
  `ModuleInterface` is compiler-internal with no semver contract;
  and depending on it at runtime would pin erly to exactly one
  Gleam release and leak unstable Gleam types into erly's public
  API. As a dev-dependency it does the one thing it is uniquely
  good at: telling us the moment we stop agreeing with the current
  compiler. It is a git dependency, because `gleam-core` is not
  published to crates.io at any version.

- **Container wire compatibility** (`tests/container_wire_compat.rs`).
  Pins that `imbl::HashMap` and `bimap::BiMap` (used by
  `gleam_core::type_::printer::Names`) cross-decode identically
  with `std::collections::BTreeMap` under `bitcode`.

- **Real fixtures** (`tests/fixtures.rs`). Committed bytes with
  committed expectations, so the corpus keeps its value if the
  `gleam-core` dependency is ever unavailable, and so a change in
  what erly *means* by a field shows up as a diff rather than as
  two implementations moving together. Includes an erly-side
  round trip.

- **Unit tests** (`tests/unit.rs`). Error paths, probe positives
  and negatives, the allocation bounds, and the two hand-written
  serde adaptors: `BigInt` decimal rendering and `i64` narrowing,
  and `Version` parsing, rendering, and ordering, including every
  string hexpm's own parser rejects. Also the legacy boundaries:
  `gleam_1_15_capnp.cache.legacy` (a real Cap'n Proto cache from
  Gleam 1.15.0, kept out of the corpus by its suffix) and a
  1.16..=1.18 `bincode`-framed header are asserted to fail both
  `probe` and `parse`.

- **Property tests** (`tests/proptest_roundtrip.rs`). Arbitrary
  bytes, bit-flipped caches, and truncated caches through `parse`
  and `probe`, asserting only that neither panics. Plus round
  trips for `BigInt` and `Version`, the two places a wire value is
  reshaped rather than mirrored and so the two places a property
  test says something a fixture cannot.

- **ADR 0018 probe tests.** Positive cases for every committed
  fixture and long-name boundary cases; negative cases for foreign
  binary formats and for near-miss headers (uppercase module name,
  out-of-range origin, invalid package name, truncated trailing
  payload).

- **No fuzz target.** `bitcode` fuzzes its own decoder upstream;
  what this crate adds on top is a type mirror with no
  hand-written framing logic beyond `probe`, and the property tests
  cover `probe` and the two hand-written adaptors.

### Known corpus gaps

The fixture corpus reaches most mirrored *types* but a minority of
mirrored *variants*, because a cache only carries a `Warning` a
program triggered, an `Origin` its directory implies, and a
`Constant` shape its source wrote. What the corpus does not reach,
`tests/constructed.rs` covers by building every variant directly:

- `Warning` -- 5 of 40 variants (`Todo`, `DeprecatedItem`,
  `UnreachableCasePattern`, `UnusedVariable`,
  `UnnecessaryDoubleIntNegation`), and only one arm each of
  `TodoKind`, `Layer`, and `UnreachablePatternReason`.
- `FeatureKind` -- none of the 19. Reaching them means writing a
  module that uses a feature *and* declaring a `gleam` version
  constraint that forbids it.
- `Origin` -- `Src` only; the fixtures are `src/` modules.
- `Constant` -- 9 of 12 (`RecordUpdate`, `Invalid`, and `Todo` are
  unreached, and with `Invalid` goes `InvalidExpression`), and 1
  of 22 `BinOp` arms (`Concatenate`).
- `ImplicitCallArgOrigin` -- none of the 5; no fixture has a
  compiler-inserted call argument in constant position.
- `ValueConstructorVariant::LocalVariable` -- unreached, and
  arguably unreachable: a module interface holds module-level
  values. It is mirrored because the compiler shares the type with
  in-memory analysis, and the wire is positional, so its variant
  index has to be right whether or not it is ever written.
- `VariableSyntax` and `VariableDeclaration` -- one arm each
  (`Variable`, `LetPattern`).
- `ReferenceKind` -- 3 of 5; `Import` and `Alias` are unreached.
- `TypeVar` -- `Unbound` is unreached; a cached interface has no
  unresolved variables left in it.
- `Opaque::Opaque` -- no fixture declares a `pub opaque type`.

## Runtime stance

Sans-io per ADR 0002. Pure data + pure codec. `Send + Sync +
'static` at the public surface. Std-only plus `serde`, `bitcode`,
and `thiserror`. No `unsafe`, no panics on user input.

`serde` here is structural rather than the optional interop
feature ADR 0014 describes: the cache format *is* a serde
encoding, so the decoder cannot exist without it, and gating it
behind a feature would gate the crate's only function.

No workspace deps: cache fields are Gleam-internal identifiers
(module paths as strings, type-variable ids as integers, source
locations as byte offsets) that do not map onto `erly-symbols`'
BEAM-side identity types. A future
`ModuleRef::from_gleam_cache_name` smart constructor (Open
question 1) is where `erly-symbols` would enter this surface, when
a caller drives the need.

## Open questions

1. **`ModuleRef` vs raw `String`.** The cache stores module names
   as strings (`"gleam/option"`); `erly-symbols::ModuleRef` is
   the toolbox's cross-language identity type. v0.1 carries
   raw `String`s because cache-internal name strings include
   transformations (`package` is separate, `name` may be
   `"a/b"` rather than `"a@b"`) that `ModuleRef`'s constructors
   would have to learn. A `ModuleRef::from_gleam_cache_name(&str)`
   smart constructor lands when a caller needs the canonical
   form.
2. **Whether `encode` earns a place long-term.** It shipped
   because the differential test needs it and the derives make it
   free, and it is genuinely useful for synthesising a cache in a
   test. Whether a real consumer writes caches for a live Gleam
   build to read is unanswered; if none appears, it stays as
   test-facing surface rather than being removed, since removing
   it would cost the strongest check this crate has.

## Notes on design choices

- **Mirror the compiler's types rather than depend on
  `gleam-core`.** See "Test strategy" for the full reasoning. The
  short version: four dozen transitive dependencies, no semver
  contract, and a hard pin to one Gleam release, in exchange for
  avoiding work that a dev-dependency oracle verifies anyway.
- **`BTreeMap` for Gleam's `HashMap`, `imbl::HashMap`, and
  `bimap::BiMap`; `BTreeSet` for `HashSet`.** `bitcode`'s serde
  bridge encodes any map through `serialize_map` and any set
  through `serialize_seq`; nothing in the format depends on hash
  iteration order, and sorting makes erly's output deterministic
  where Gleam's is not.
- **`u64` for Gleam's `usize`.** `serde` and `bitcode` encode
  `usize` as a 64-bit unsigned integer; spelling it `u64` makes
  the wire width visible at the type rather than implied.
- **`Box<Type>` for Gleam's `Arc<Type>`.** Shared ownership is not
  on the wire. `serde` serialises `Arc<T>` and `RefCell<T>`
  transparently as `T`, so `Box` and `Arc` are interchangeable
  here, and `Box` avoids needing serde's `rc` feature.
- **Owned `String` over `&str` borrowed from the input.**
  The decoded tree is built in one pass and handed to callers who
  outlive the byte buffer.
