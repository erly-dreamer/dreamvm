# erly-gleam-cache

Status: ready
Release: v0.1
Layer: 2 (no workspace crate dependencies; std + `serde` + `bincode` + `thiserror`)

## What this crate is

A reader and writer for Gleam's per-module type cache file
(`build/<target>/<package>/_gleam_artefacts/<mod>.cache`). The
cache contains the type signatures, constructor shapes, record
accessors, module references, replayed warnings, inlinable
function bodies, and source-location metadata Gleam needs to
type-check downstream modules without re-reading their `.gleam`
source.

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

Reference: `~/github/gleam-lang/gleam/compiler-core/src/metadata.rs`
(the encoder and decoder, six lines of `bincode` calls),
`compiler-core/src/type_.rs` (`ModuleInterface` and the type
system), `compiler-core/src/ast.rs` and `ast/constant.rs` (the
constant tree), `compiler-core/src/type_/error.rs` (`Warning`),
`compiler-core/src/inline.rs` and `exhaustiveness.rs` (the
inlining IR and compiled decision tree). Treat the Gleam compiler
as the authority; do not infer field semantics from a field name
alone.

## The wire format

Gleam 1.16.0 replaced the Cap'n Proto schema with `serde` +
`bincode` outright (upstream commit titled "Switch from
cap'n'proto to serde"). `compiler-core/src/metadata.rs` is now:

```rust
pub fn encode(module: &ModuleInterface) -> Result<Vec<u8>, bincode::error::EncodeError> {
    bincode::serde::encode_to_vec(module, bincode::config::legacy())
}

pub fn decode(bytes: &[u8], ids: UniqueIdGenerator) -> Result<ModuleInterface, bincode::error::DecodeError> {
    bincode::serde::decode_from_slice(bytes, bincode::config::legacy())
        .map(|(module, _)| remap_type_variable_ids(module, ids))
}
```

There is no `.capnp` file and no `capnp` dependency anywhere in
the 1.16.0 tree.

Two consequences drive this crate's shape.

**The encoding is positional.** `bincode::config::legacy()` is
little-endian with fixed-width integers. No struct field name and
no enum variant name reaches the wire -- only declaration order,
variant index, and integer width. A decoder therefore cannot
"read the fields it cares about": it has to mirror the whole of
`ModuleInterface` and every type reachable from it, in order, or
it reads garbage. That is why `src/types.rs`, `src/exhaustiveness.rs`,
and `src/inline.rs` between them mirror around eighty compiler
types including the compiled-case decision tree, and why the
`gleam-core` differential test is load-bearing rather than
decorative: a swapped field produces plausible values, not an
error.

It also means a decode/re-encode round trip cannot be the check.
Two same-typed fields declared in the wrong order are read into
each other's slots and written back out in the mirror's own order,
reproducing the input bytes exactly; the same holds for a
permutation of enum variants with identical payloads. The
differential therefore compares the two implementations' values by
*name* -- field names in declaration order, variant names, integer
widths -- which is the information the wire discards. See "Test
strategy".

**`remap_type_variable_ids` is not part of the format.** Gleam's
`decode` runs it after `bincode` returns, renumbering type
variables through a fresh `UniqueIdGenerator` so ids do not
collide with the ids already live in the compiler session. It is a
post-pass over decoded data. erly surfaces the ids as written.

## Supported Gleam versions

**Gleam 1.16.0 and later, within the 1.16 series.** Caches written
by Gleam 1.15 and earlier are Cap'n Proto and are rejected.

There is no compatibility window to maintain across that boundary.
Gleam stamps the build directory with the compiler version and
deletes it wholesale on a mismatch --
`compiler-core/src/build/project_compiler.rs`, `check_gleam_version`,
which reads the stamp, compares against `COMPILER_VERSION`, and
calls `delete_directory` on the whole target build path if they
differ. So a 1.15-era cache cannot coexist with a 1.16 compiler:
whichever compiler is installed has already removed the other's
caches. Carrying a second decoder would mean carrying a format
nothing alive emits.

The workspace has no Gleam analogue of
`docs/stewardship/peer-otp-range.md`, and one release boundary does
not earn a stewardship doc. The policy lives here:

- The supported version is the `gleam` pin in `mise.toml`, which
  is also the `gleam-core` dev-dependency tag in `Cargo.toml` and
  the `GLEAM_VERSION` constant in
  `crates/xtask/src/oracle/gleam_cache.rs`. Those three move
  together or the build breaks, which is the intended coupling.
- `ModuleInterface` is compiler-internal and carries no stability
  guarantee. A future release may reshape it with no ceremony,
  and Gleam owes us no deprecation window.
- What a reshape looks like from here is a decode error, never
  wrong data: any field this crate does not model leaves bytes
  unconsumed, and `parse` rejects trailing bytes. A reshape that
  preserved the total byte length while permuting fields would
  evade that, which is the residual risk the differential test
  exists to cover.
- Bumping the pin means: move all three references, regenerate the
  fixture corpus, re-run the differential suite, and revisit this
  section.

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
per cache with nothing around it, so leftover bytes are an error
rather than something to skip -- and that check is what turns "a
field we failed to model" into a loud failure.

`encode` is the inverse, and produces bytes the Gleam compiler
itself accepts (the differential suite round-trips through
`gleam_core`). It writes map-valued fields in sorted key order,
which Gleam's `HashMap`-backed encoder does not guarantee, so
re-encoding a cache is not guaranteed to reproduce its bytes
exactly; it produces bytes that decode to the same interface. The
total length is preserved, since `bincode` writes each map entry
independently.

`probe` returns `true` if `bytes` look like a cache. It reads the
first three fields' framing: a plausible name length, a name over
the Gleam module-path alphabet, an origin discriminant in range,
and a plausible package length that fits the remaining input. Per
ADR 0018. Never panics; no allocation.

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
    pub inline_functions: BTreeMap<String, InlinableFunction>,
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
  `FieldMap`, `VariableOrigin`), accessors (`AccessorsMap`,
  `RecordAccessor`), references (`References`, `Reference`,
  `ReferenceKind`), source positions (`SrcSpan`, `LineNumbers`,
  `Character`), the constant tree (`Constant`, `CallArg`,
  `BitArraySegment`, `BitArrayOption`, `RecordBeingUpdated`,
  `RecordUpdateArg`, `Inferred`, `InvalidExpression`,
  `FloatValue`), and `Warning` with its supporting enums.
- `exhaustiveness` -- `CompiledCase` and the decision tree
  (`Decision`, `Body`, `BoundValue`, `RuntimeCheck`,
  `FallbackCheck`, `BitArrayTest`, `MatchTest`, `SizeTest`,
  `ReadAction`, `ReadSize`, `ReadType`, `Offset`,
  `OffsetCalculation`, `VariableUsage`, `BitArrayMatchedValue`,
  `Variable`, `VariantMatch`, and friends).
- `inline` -- `InlinableFunction` and its IR
  (`InlinableExpression`, `InlinableClause`, `InlinablePattern`,
  `InlinableType`, `InlinableValueConstructor`,
  `InlinableArgument`, `InlinableParameter`).
- `bigint` -- `BigInt` and `Sign`, wire-compatible with
  `num-bigint`'s documented-stable `(i8, Vec<u32>)` serde form.
  Mirrored rather than depended on, to hold the crate at three
  dependencies. `Display` renders decimal; `to_i64` narrows when
  it fits.
- `version` -- `Version` and `Identifier`, wire-compatible with
  `hexpm`'s. Note that `hexpm::Version` serialises as a *string*,
  not a struct of integers, so `minimum_required_version` is a
  length-prefixed `"1.1.0"` on the wire.
- `bits` -- `BitSeq`, `BitIdx`, and `BitSeqError`,
  wire-compatible with `bitvec`'s `BitVec<u8, Msb0>`. This is the
  one corner of the format whose bytes depend on a Rust type path:
  `bitvec` serialises `core::any::type_name::<O>()` as its first
  field, so the string `"bitvec::order::Msb0"` is literally in the
  cache.

  These two are the only mirrored types with private fields and
  checked constructors, because `bitvec`'s decoder is not a plain
  derive -- it rejects an `order` string that is not its own
  `type_name`, a `width` that is not the register's bit count, an
  `index` at or past that width, and a `head + bits` running past
  the backing store. A derived mirror would accept all four, which
  is both a decoder fabricating a value from bytes the format
  refuses (`resilience.md`) and an encoder able to write a cache
  the compiler cannot read.

  ```text
  impl BitIdx {
      pub fn new(width: u8, index: u8) -> Result<Self, BitSeqError>;
      pub fn width(self) -> u8;
      pub fn index(self) -> u8;
  }

  impl BitSeq {
      pub fn new(
          order: String,
          head: BitIdx,
          bits: u64,
          data: Vec<u8>,
      ) -> Result<Self, BitSeqError>;
      pub fn order(&self) -> &str;
      pub fn head(&self) -> BitIdx;
      pub fn bits(&self) -> u64;
      pub fn data(&self) -> &[u8];
  }
  ```

  One `bitvec` behaviour is deliberately not mirrored: `bitvec`
  masks the dead bits of a partial edge element to zero when it
  writes, but does not require them to be zero when it reads.
  `BitSeq` surfaces `data` verbatim, so erly re-encodes a cache
  byte-for-byte where `bitvec` would normalise it. Rejecting
  nonzero dead bits would be narrower than the format; clearing
  them would be a decoder rewriting its input.

### Error type

```text
pub enum GleamCacheError {
    /// Input over `MAX_CACHE_BYTES`. Checked before any allocation.
    TooLarge { len: usize, limit: usize },

    /// Not a well-formed encoding of a module interface: truncated
    /// input, a length prefix that runs off the end, an
    /// out-of-range enum discriminant, non-UTF-8 in a string
    /// field, or a version string that does not parse.
    Decode { source: bincode::error::DecodeError },

    /// Decoded a module interface but did not use all the input.
    /// Most often a cache written by a Gleam release whose
    /// `ModuleInterface` has fields this crate does not model.
    TrailingBytes { consumed: usize, len: usize },

    /// The module interface could not be encoded.
    Encode { source: bincode::error::EncodeError },
}
```

`GleamCacheError` implements `std::error::Error` and `Display`, is
`#[non_exhaustive]`, and carries the `bincode` failure as a
`#[source]` rather than stringifying it.

`version::VersionParseError` is a separate typed error for the
standalone `Version::parse` entry point; inside `parse` it arrives
wrapped in `Decode`, because that is where serde puts a custom
deserialiser's error. `bits::BitSeqError` is the same arrangement
for `BitSeq::new` and `BitIdx::new`:

```text
pub enum BitSeqError {
    /// The `order` field is not `bitvec`'s `type_name` for `Msb0`.
    UnknownOrder { order: String },

    /// The `width` field is not the storage element's bit count.
    WrongWidth { width: u8 },

    /// The head index is at or past the storage element's width.
    IndexOutOfRange { index: u8, width: u8 },

    /// The live bits run past the end of the backing store.
    TooLong { index: u8, bits: u64, capacity: u64 },
}
```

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

`bincode::config::legacy()` alone is `NoLimit`, and `bincode`'s
`claim_container_read` is a **no-op when no limit is configured**.
A twenty-byte file whose first string length prefix claims 2^60
bytes therefore reaches `alloc::vec![0u8; 2^60]` and aborts the
process. Two bounds close that:

- `parse` rejects input over `MAX_CACHE_BYTES` (64 MiB) before
  `bincode` sees anything. This is a cheap up-front check on the
  length of the *input*; on its own it does nothing about an
  invented length prefix, since the twenty-byte file above passes
  it.
- The decode configuration is `legacy().with_limit::<MAX_CACHE_BYTES>()`,
  which makes the container claims checked. `with_limit` touches
  only the decoder's accounting, never the bytes, so decode and
  encode stay on one format.

The second bound covers what `bincode`'s own `Decode` impls
allocate, which through the serde bridge means every `String`
field: `deserialize_string` calls `String::decode`, which is
`Vec::<u8>::decode`, which claims the length before allocating.
It does **not** cover `Vec<T>` for `T` other than `u8`, or
`BTreeMap` -- the serde bridge's `deserialize_seq` and
`deserialize_map` read the length and pass it to the visitor as a
size hint without claiming it. Those are bounded instead by
`serde`'s own cautious pre-allocation, which caps a size hint at
one mebibyte's worth of elements, after which the decode runs out
of input and fails. Both paths end in an error rather than an
allocator abort, which is the property that matters; they get
there by different routes, and a test pins each.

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
- **Interpreting the compiled-case decision tree.**
  `exhaustiveness::CompiledCase` is decoded faithfully because the
  positional format leaves no choice, but walking it to answer
  "is this match exhaustive" would be reimplementing the
  compiler's checker against an IR with no stability guarantee.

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
- Every `GleamCacheError` variant covered by a test. `TooLarge`,
  `Decode`, and `TrailingBytes` are reachable through `parse`;
  `Encode` is unreachable for any inhabitant of `ModuleInterface`
  short of an allocation failure inside `bincode`, and is
  documented as such rather than faked.
- Allocation bound proved by a test that feeds a 2^60 length
  prefix through `parse`.
- Real-fixture corpus under `crates/erly-gleam-cache/tests/fixtures/`,
  regenerated by `cargo xtask gen-gleam-cache-fixtures`, covering:
  - `gleam_stdlib_option` -- `Option(a)`; two constructors, one
    parameterised.
  - `gleam_stdlib_result` -- `Result(a, b)`; two type parameters.
  - `gleam_external` -- `@external` bindings for both targets.
  - `gleam_internal` -- `@internal` types and values.
  - `gleam_records` -- record accessors, multi-variant accessor
    sets, doc comments.
  - `gleam_constants` -- every `Constant` variant, including a
    multi-limb `BigInt` and bit-array segment options.
  - `gleam_warnings` -- replayed `Warning`s.
  - `gleam_inline_result` -- `gleam/result` from `gleam_stdlib`,
    the only source of `inline_functions` and hence of
    `CompiledCase`.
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
  20 KB; a large stdlib module is a few tens of KB.
- Budget: under 5 milliseconds per `parse` call. `bincode`
  fixed-int decoding is close to a memcpy; the allocation of the
  owned tree dominates.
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
  assertion itself. `bincode::serde::decode_from_slice` is called
  directly rather than `gleam_core::metadata::decode`, to skip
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
  `tests/common/shape.rs` is the recorder; the sole structural
  equivalence it allows is a map against a sequence of pairs, which
  is the documented `im::HashMap` -> `Vec<(K, V)>` mirror, plus a
  sorted fallback for `HashSet` iteration order.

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

  This is also the only thing that exercises `bits::BitSeq` against
  `bitvec`'s own decoder, and the only thing that reaches
  `exhaustiveness`'s bit-array machinery at all.

  `gleam_core::inline::InlinableFunction` is `pub(crate)` and so
  unnameable from a dev-dependent test, but that does not exclude
  the inlining IR: the values are built on erly's side and the
  compiler-side value is only ever handled as a whole
  `ModuleInterface`, whose derived `Serialize` walks into the IR
  without anyone naming its types.

  `gleam-core` is a **dev-dependency only**, and must stay one. It
  is the whole compiler plus its docs generator (four dozen direct
  dependencies including a template engine, a markdown parser, an
  age encryption implementation, and an SPDX licence parser);
  `ModuleInterface` is compiler-internal
  with no semver contract; and depending on it at runtime would
  pin erly to exactly one Gleam release and leak unstable Gleam
  types into erly's public API. As a dev-dependency it does the one
  thing it is uniquely good at: telling us the moment we stop
  agreeing with the current compiler.

  It is a git dependency, because `gleam-core` is not published to
  crates.io at any version. Building it needs `ecow` held at
  0.2.6 -- `gleam-core` 1.16.0 declares `ecow = "0"` but does not
  compile against 0.3.0, whose additional `PartialEq<EcoString>`
  impls make `function_name.as_ref() == name` ambiguous in
  `compiler-core/src/javascript/expression.rs`. The workspace
  lockfile pins it. That pin is a Gleam bug worked around, not a
  choice, and is recorded in `docs/upstream-issues.md`.

- **Real fixtures** (`tests/fixtures.rs`). Committed bytes with
  committed expectations, so the corpus keeps its value if the
  `gleam-core` dependency is ever unavailable, and so a change in
  what erly *means* by a field shows up as a diff rather than as
  two implementations moving together. Includes an erly-side
  round trip and a re-encoded-length check.

- **Unit tests** (`tests/unit.rs`). Error paths, probe positives
  and negatives, the two allocation bounds (one test per path --
  the claimed-length path and the size-hint path), and the three
  hand-written serde adaptors: `BigInt` decimal rendering and `i64`
  narrowing; `Version` parsing, rendering, and ordering, including
  every string hexpm's own parser rejects; and `BitSeq` / `BitIdx`
  validation, both through the constructors and through a decode of
  deliberately corrupted bytes. Also the version boundary:
  `gleam_1_15_capnp.cache.legacy` is a real Cap'n Proto cache from
  Gleam 1.15.0, kept out of the corpus by its suffix, asserted to
  fail both `probe` and `parse`. It cannot be regenerated once 1.15
  is gone, which is the point of committing it.

- **Property tests** (`tests/proptest_roundtrip.rs`). Arbitrary
  bytes, bit-flipped caches, and truncated caches through `parse`
  and `probe`, asserting only that neither panics. Plus round
  trips for `BigInt` and `Version`, the two places a wire value is
  reshaped rather than mirrored and so the two places a property
  test says something a fixture cannot.

- **ADR 0018 probe tests.** Positive cases for every committed
  fixture; negative cases for foreign binary formats and for
  near-miss headers (uppercase module name, out-of-range origin,
  package length running off the end).

- **No fuzz target.** `bincode` fuzzes its own decoder upstream;
  what this crate adds on top is a type mirror with no
  hand-written framing logic, and the property tests cover the two
  hand-written adaptors.

### Known corpus gaps

The fixture corpus reaches most mirrored *types* but a minority of
mirrored *variants*, and the shortfall is structural rather than a
matter of adding one more fixture. What the corpus does not reach,
`tests/constructed.rs` covers by building the value directly; this
section is what motivates that suite existing.

The `exhaustiveness` tree is the largest gap. It is only written
for an *inlinable* function, and Gleam's inlining allowlist
(`compiler-core/src/inline.rs`, `is_inlinable`) is exactly
`gleam/bool.guard`, `gleam/bool.lazy_guard`, `gleam/result.try`,
`gleam/result.map`, and `gleam/result.map_error` -- plus a
test-only `testing.always_inline` gated on `cfg!(test)`. The
corpus's one inlining source is `gleam/result`, so the whole tree
is reached through three `case`s over `Result`. That reaches
`Decision::{Switch, Run}`, `RuntimeCheck::Variant`,
`FallbackCheck::RuntimeCheck`, `VariantMatch::ExplicitlyMatchedOn`,
and `BoundValue::Variable`, and nothing else -- not
`Decision::{Guard, Fail}`, not the other eight `RuntimeCheck`
variants, not the other two `FallbackCheck`s, and none of the
bit-array machinery (`BitArrayTest`, `SizeTest`, `MatchTest`,
`ReadAction`, `ReadSize`, `ReadType`, `Offset`,
`OffsetCalculation`, `VariableUsage`, `BitArrayMatchedValue`,
`IntToBitsError`, `StringEncoding`, `bits::BitSeq`,
`bits::BitIdx`), which additionally needs an inlinable function
that pattern-matches a bit array -- and none of the five does.

That last reachability argument is explicitly temporary. The
allowlist's own doc comment says it "just checks it against a list
of stdlib functions we want to prioritise inlining, but later it
will be changed to a more complicated heuristic"
(`compiler-core/src/inline.rs`, `function_to_inlinable`). When it
widens, the fixture corpus should grow a bit-array case.

The rest of the shortfall is ordinary: a cache only carries a
`Warning` a program triggered, an `Origin` its directory implies,
and a `Constant` shape its source wrote.

- `Warning` -- 5 of 39 variants (`Todo`, `DeprecatedItem`,
  `UnreachableCasePattern`, `UnusedVariable`,
  `UnnecessaryDoubleIntNegation`), and only one arm each of
  `TodoKind`, `Layer`, and `UnreachablePatternReason`.
- `FeatureKind` -- none of the 18. Reaching them means writing a
  module that uses a feature *and* declaring a `gleam` version
  constraint that forbids it.
- `Origin` -- `Src` only; the fixtures are `src/` modules.
- `Constant` -- 9 of 11; `RecordUpdate` and `Invalid` are
  unreached, and with `Invalid` goes all of `InvalidExpression`.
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
- `InlinableType` -- 3 of 11 (`Other`, `Function`, `Result`), and
  `InlinableValueConstructor::Function` is unreached.
- `Opaque::Opaque` -- no fixture declares a `pub opaque type`.

## Runtime stance

Sans-io per ADR 0002. Pure data + pure codec. `Send + Sync +
'static` at the public surface. Std-only plus `serde`, `bincode`,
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
  short version: 33 transitive dependencies, no semver contract,
  and a hard pin to one Gleam release, in exchange for avoiding
  work that a dev-dependency oracle verifies anyway.
- **`BTreeMap` for Gleam's `HashMap`, `BTreeSet` for `HashSet`.**
  `bincode` writes a map as a length followed by key/value pairs;
  nothing in the format depends on the order, and sorting makes
  erly's output deterministic where Gleam's is not. `Vec<(K, V)>`
  is used where the key type is not `Ord` (the `im::HashMap`s
  inside `Offset`), which is byte-identical for the same reason: a
  sequence of pairs and a map of pairs have the same encoding.
- **`u64` for Gleam's `usize`.** `bincode` widens `usize` to
  `u64`; spelling it `u64` makes the wire width visible at the
  type rather than implied.
- **`Box<Type>` for Gleam's `Arc<Type>`.** Shared ownership is not
  on the wire. `serde` serialises `Arc<T>` and `RefCell<T>`
  transparently as `T`, so `Box` and `Arc` are interchangeable
  here, and `Box` avoids needing serde's `rc` feature.
- **Owned `String` over `&str` borrowed from the input.**
  `bincode`'s legacy string encoding could be borrowed from, but
  the decoded tree is built in one pass and handed to callers who
  outlive the byte buffer.
