# erly-source

Status: ready
Release: v0.1
Layer: 2 (no workspace dependencies; tree-sitter + rowan)

## What this crate is

Tree-sitter-backed source parsing for Erlang, Elixir, and Gleam,
producing rowan green trees plus byte-range and line-column
projections. The rowan tree is the lossless concrete syntax tree
(CST) representation that's been adopted by IDE-shaped callers
(rust-analyzer is the canonical example); tree-sitter is the
incremental, error-tolerant parser that produces it.

Tool builders reach for this crate when they need:

- Precise byte-offset spans for diagnostic rendering, jump-to-
  definition, hover, etc.
- Lossless source representation: comments, whitespace, and
  formatting all preserved (the BEAM `Dbgi` chunk does not
  preserve these; the source CST does).
- Incremental re-parse on edited buffers (LSP-style
  responsiveness).
- A common surface across the three BEAM-target languages.

The crate does **not** type-check, lint, or interpret source.
Source is the substrate for *spans* and *editor responsiveness*;
analysis substrate is BEAM bytes (`erly-beam-format`,
`erly-erl-ast`).

The crate is **sans-io**: it accepts source bytes and produces a
parse result. File reading, project discovery, and incremental
buffer management belong to callers (`erly-project`, an LSP
adapter, etc.).

References:

- `https://tree-sitter.github.io/tree-sitter/` — incremental
  parser library docs.
- `https://docs.rs/rowan/` — rowan green/red tree library.
- `https://github.com/WhatsApp/tree-sitter-erlang` — Erlang
  grammar.
- `https://github.com/elixir-lang/tree-sitter-elixir` — Elixir
  grammar.
- `https://github.com/gleam-lang/tree-sitter-gleam` — Gleam
  grammar.
- Prior-art Rust/BEAM source-analysis crate (single-crate, multi-language shape) —
  reference for the parse/CST pipeline (port without copying
  analyser-specific suppression and salsa pieces).

## Scope

A single crate exposing the `Language` selector, the
`ParsedSource` value, span helpers, and a `parse` entry point.

### Input shape

```text
pub fn parse(language: Language, source: &str) -> ParsedSource;

pub fn parse_with_options(
    language: Language,
    source: &str,
    options: &ParseOptions,
) -> ParsedSource;
```

`parse` accepts source bytes (UTF-8) and returns a `ParsedSource`.
The function never returns `Err`; tree-sitter always produces a
tree (with `ERROR` nodes inserted for unrecognised input). Parse
errors are surfaced in the `errors` field of `ParsedSource`, not
as a `Result`.

`parse_with_options` allows tuning incremental-re-parse hooks (an
optional previous `tree_sitter::Tree` to build on). Default
`ParseOptions` are equivalent to `parse`.

### Output shape

```text
pub enum Language {
    Erlang,
    Elixir,
    Gleam,
}

impl Language {
    /// Detect from a file extension string (without leading dot).
    /// Recognises `erl`, `hrl`, `escript` (Erlang); `ex`, `exs`
    /// (Elixir); `gleam` (Gleam). Returns `None` for unrecognised
    /// extensions.
    pub fn from_extension(ext: &str) -> Option<Language>;

    /// Detect from a path by inspecting its extension. Convenience
    /// over `from_extension`.
    pub fn from_path(path: &Path) -> Option<Language>;
}

pub struct ParsedSource {
    pub language: Language,
    /// The original source text. `Arc<str>` so callers can hold
    /// references without copying.
    pub source: Arc<str>,
    /// The live tree-sitter tree. Kept so callers can do
    /// incremental re-parses (`tree_sitter::Tree::edit` plus
    /// `parse_with_options(prev_tree)`).
    pub tree: tree_sitter::Tree,
    /// Rowan green-tree mirror of the tree-sitter parse. Walked
    /// via `rowan::SyntaxNode::new_root(green.clone())`.
    pub green: GreenNode,
    /// Tree-sitter `kind` strings, in pre-order traversal order,
    /// parallel to the green tree's nodes. Callers that want
    /// finer-grained classification than rowan's `SyntaxKind`
    /// hash can match on the raw grammar names.
    ///
    /// Synthetic `"$gap"` entries appear for source bytes not
    /// assigned to any tree-sitter node (whitespace, comments
    /// outside named nodes). Filter these if you want only
    /// grammar node kinds.
    /// Grammar-owned static kind names in CST traversal order.
    /// No per-node string allocation.
    pub kind_strings: Vec<&'static str>,
    /// Parse errors recovered from `ERROR` and `MISSING` nodes.
    /// Empty for clean input.
    pub errors: Vec<ParseError>,
}

pub struct ParseError {
    /// Byte range of the error in the source.
    pub span: ByteRange,
    /// Short human-readable description ("syntax error at ...",
    /// "missing close bracket", etc.). Not a stable API surface;
    /// callers do not parse this string.
    pub message: String,
}

/// `ParseError` implements `Display` (message plus byte span)
/// and `std::error::Error`, so downstream crates can hold it in
/// a `#[source]` field instead of flattening it to a `String`.
impl std::fmt::Display for ParseError { /* ... */ }
impl std::error::Error for ParseError {}

pub struct ParseOptions {
    /// Optional previous tree to build on for incremental re-parse.
    /// The caller is responsible for calling `tree_sitter::Tree::edit`
    /// before passing the tree here.
    pub previous_tree: Option<tree_sitter::Tree>,
}

/// Byte-offset range, half-open `[start, end)`. Matches
/// `tree_sitter::Range`'s byte-offset shape.
pub struct ByteRange {
    pub start: u32,
    pub end: u32,
}

/// One-based line / one-based column. Column is in UTF-8 bytes
/// (NOT codepoints, NOT UTF-16). LSP callers transform via the
/// `LineMap` API.
pub struct LineColumn {
    pub line: u32,
    pub column: u32,
}

pub struct LineMap { /* line-start byte offsets */ }

impl LineMap {
    /// Build from source bytes. O(n) one-time cost; the resulting
    /// map answers offset -> (line, column) in O(log n).
    pub fn new(source: &str) -> Self;

    /// Translate a byte offset into a `LineColumn`.
    pub fn line_column(&self, offset: u32) -> LineColumn;

    /// Translate a byte range into start + end `LineColumn`s.
    pub fn range(&self, span: ByteRange) -> (LineColumn, LineColumn);

    /// Translate `LineColumn` (1-based) back to a byte offset.
    /// Returns `None` if line is past the source or column past
    /// the line's length.
    pub fn offset(&self, lc: LineColumn) -> Option<u32>;
}

/// Rowan SyntaxKind. The numeric tag is caller-opaque; callers
/// rely on the `kind_strings` field of `ParsedSource` for grammar-
/// level classification. The kind values are stable within an
/// erly-source release but not across releases (treat as opaque).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SyntaxKind(pub u16);

/// Type alias for the rowan SyntaxNode parameterised over a
/// language-agnostic kind. Callers typically work with this
/// type for tree walking.
pub type SyntaxNode = rowan::SyntaxNode<RowanLanguage>;
pub type SyntaxToken = rowan::SyntaxToken<RowanLanguage>;
pub type SyntaxElement = rowan::SyntaxElement<RowanLanguage>;
```

`RowanLanguage` is an empty (uninhabited) enum implementing
`rowan::Language` with `Kind = SyntaxKind`. Re-exported from `rowan` are
`GreenNode`, `Direction`, `NodeOrToken`, `WalkEvent`, etc. so
callers do not need to depend on `rowan` directly.
`NodeOrToken` is the sum type used for pattern-matching on tree
walk results.

### Error handling

`parse` and `parse_with_options` are total: they always return a
`ParsedSource`. Tree-sitter's recovery model means even broken
input produces a tree; the `errors` field captures recovery sites.

The crate does NOT panic on user input. The only panics are on
internal invariant violations: a grammar fails to load (only
possible if the linked grammar version is incompatible at link
time, not from input bytes), or tree-sitter returning no tree
without cancellation having been set (a library-level invariant
the crate does not arm).

## Out of scope

### Out of domain

- **Lossy AST representations.** This crate exposes the lossless
  CST. Higher-layer crates (`erly-erl-ast`) do AST-shaped
  abstractions.
- **Type checking, name resolution, callgraph.** Analysis lives
  above source; source is the substrate.
- **Suppression/comment-attribute extraction.** Analyser-specific
  concept tied to a rule engine; not portable as a foundation primitive.
  A caller that wants suppressions builds its own visitor over
  the rowan tree.
- **Salsa-aware parsing.** Per ADR 0003, salsa adapters are
  separate crates (`erly-source-salsa` if and when a caller
  needs it).
- **File I/O, project discovery.** Belongs to `erly-project`
  and callers.
- **LSP framing.** A caller pulls in `lsp-server` directly.

### Deferred (speculative ergonomics)

- **Per-language `kind` enums.** Rather than the caller-opaque
  `SyntaxKind(u16)`, an Erlang caller might want
  `ErlangSyntaxKind::Module`, `ErlangSyntaxKind::Function`, etc.
  The `kind_strings` field already provides grammar-level
  classification via string match; typed enums are sugar on that
  complete surface. Generation would require a build.rs walking
  each grammar's `node-types.json`, adding workspace build
  complexity for a convenience layer with no domain-completeness
  basis. Waits for a caller per `simplicity.md`.
- **Incremental re-parse helper.** `parse_with_options` accepts
  a previous tree, providing the incremental re-parse capability.
  A higher-level "apply edit to source and re-parse" helper is
  sugar on that surface. The edit-application model varies per
  caller (LSP textDocument/didChange, rope buffer, raw byte
  offsets); picking one shape would constrain the others without
  a domain-completeness basis. Waits for a caller per
  `simplicity.md`.
- **Span queries by node-name.** A `find_first_node(syntax: &SyntaxNode,
  name: &str)` helper would reduce boilerplate for callers
  walking the tree to find named productions. Rowan's standard
  traversal API (`descendants_with`, `children_with`) already
  covers the capability; the helper is sugar. Waits for a
  caller per `simplicity.md`.

## Definition of done for v0.1

- `Language` enum with the three variants and detection helpers.
- `ParsedSource`, `ParseError`, `ParseOptions`, `ByteRange`,
  `LineColumn`, `LineMap` types.
- `parse` and `parse_with_options` functions.
- `RowanLanguage` `rowan::Language` impl + re-exported rowan
  types (`SyntaxNode`, `SyntaxToken`, `SyntaxElement`,
  `GreenNode`, `NodeOrToken`, `Direction`, `WalkEvent`).
- Real-fixture corpus: at minimum 3 small source files per
  language (9 total) under
  `crates/erly-source/tests/fixtures/`, each accompanied by a
  brief description of what grammatical features it exercises.
- Tests:
  - Per-fixture `parse` smoke test (parse succeeds, errors empty
    for syntactically-clean inputs).
  - Per-fixture structural assertion: walking the rowan tree
    yields a known number of nodes / a specific named node is
    reachable / a specific span resolves to expected
    line+column.
  - Round-trip property: source text roundtrips through the
    parser-emitted green tree (`SyntaxNode::text() == source`)
    for every fixture.
  - Determinism property: `parse(lang, src) == parse(lang, src)`
    yields equal `green` trees and equal `kind_strings`.
  - Per-language extension-detection test for `from_extension`
    and `from_path`.
- Layer 2 entry in `crates/xtask/src/main.rs::layer_map`.
- All five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and
  `02-roadmap.md` row updated.

## Trust model

Inputs are user-supplied source bytes from the user's own
toolchain. Same-access caveat applies. Tree-sitter's recovery
model means malformed input produces a recovery tree, not a
panic; we surface recovery via `ParseError`. No adversarial-input
hardening per ADR's foundation-tier trust posture.

## Performance budget

- Workload: per-source-file parse. A typical file is hundreds to
  a few thousand lines.
- Budget: under 5 milliseconds per `parse` call on a typical
  file; under 50 milliseconds on a 10kLoC file. Tree-sitter is
  the dominant cost; rowan green-tree construction is linear in
  node count.
- Kind-name collection stores tree-sitter's grammar-owned
  `&'static str` values and one static `"$gap"` sentinel directly.
  It allocates the traversal Vec, but not one owned string per CST
  node or gap.
- Error collection follows tree-sitter's `has_error` summary bit
  and skips clean subtrees. Clean inputs therefore do not incur a
  second full-tree walk just to prove that no recovery nodes exist.
- Line-map construction reserves a conservative line-count estimate from
  source byte length, then fills the table in one pass. Newline-dense input
  retains geometric growth without imposing a second source scan.
- `benches/parse.rs` covers 2,000-declaration Erlang, Elixir,
  and Gleam inputs so CST allocation changes have a realistic
  multi-language measurement.

## Test strategy

- **Unit tests.** `LineMap` round-trip; `Language::from_extension`
  for every documented extension and a sample of unrecognised
  ones.
- **Real fixtures.** Nine committed source files (3 per language)
  exercising distinct grammatical features.
- **Round-trip property tests.** `SyntaxNode::text() == source`
  for every fixture.
- **Determinism property tests.** `parse(lang, src) == parse(lang,
  src)` for every fixture.
- **Kind storage tests.** Exact static-vs-former-owned kind
  sequences for representative Erlang, Elixir, and Gleam fixtures;
  compile-time `'static` acceptance, grammar root pointer identity,
  and repeated-gap sentinel pointer identity.
- **Criterion benchmark.** `benches/parse.rs` parses synthetic
  2,000-declaration source files for all three grammars.
- **Safety tests** (`tests/error_snippet.rs`, 4 tests):
  `ParseError::message` safe truncation at UTF-8 codepoint
  boundaries -- covers the multi-byte character near the 40-byte
  truncation limit path that syntactically-clean fixtures do not
  reach.
- **Incremental re-parse test** (`tests/incremental.rs`, 1 test):
  verifies `parse_with_options(prev_tree)` produces a correct
  result after a source edit; exercises the
  `tree_sitter::Tree::edit` + incremental-parse API.
- **No differential oracle.** The only "other implementation" of
  each grammar is the upstream tree-sitter grammar itself; we
  *are* using it. ADR 0010's view-crate inheritance criterion
  applies: this crate is a typed projection over what the
  upstream grammar produces. A real-fixture corpus + structural
  assertion is the discipline.
- **No fuzz target at v0.1.** Tree-sitter fuzzes its own parsers
  upstream. A libfuzzer target on top is speculative ergonomics:
  no real-world corpus has exposed a parser issue we cannot
  reproduce by hand.

## Runtime stance

Sans-io per ADR 0002. Pure data + pure parser. `Send + Sync +
'static` at the public surface (`tree_sitter::Tree` is `Send`
across versions used here). Std-only plus `tree-sitter`,
`tree-sitter-erlang`, `tree-sitter-elixir`, `tree-sitter-gleam`,
`rowan`. No `unsafe`, no panics on user input, no logging.

## Open questions

1. **Language detection ambiguities.** `.escript` files are
   Erlang but with a shebang prefix; `.exs` files are Elixir
   scripts. Detection is by extension only at v0.1; content-
   sniffing helpers (e.g. recognise a `#!` line) are speculative
   ergonomics: extension detection covers the common case, and
   no caller has needed content sniffing.
2. **Incremental re-parse ergonomics.** v0.1 ships
   `parse_with_options(previous_tree)` but no edit-application
   helper (speculative ergonomics; see Deferred above). Whether
   to ship a `Source::apply_edit(edit) -> Self` shape or expect
   the caller to drive `tree_sitter::Tree::edit` directly has
   no single right answer without a concrete caller's edit
   model to anchor the shape.
3. **Tree-sitter grammar version pinning.** v0.1 pins specific
   versions of the three grammar crates in `Cargo.toml`.
   Bumping is deliberate (regenerate fixtures, re-verify
   structural assertions). Whether bumps need a dedicated xtask
   command is a follow-on decision.

## Notes on design choices

- **`SyntaxKind(u16)` opaque to callers.** Per-language typed
  kind enums would be ergonomic but would require build.rs
  generation. v0.1 trades that for a simpler build via
  `kind_strings` for grammar-level classification.
- **Three languages in one crate (NOT three per-language
  crates).** The shared infrastructure (rowan plumbing, span
  types, line maps, language detection) dominates over the
  per-language grammar selection. Splitting per-language would
  duplicate the infrastructure or require a base-plus-adapters
  shape; the single-crate shape matches the ergonomics tool builders expect (one dep, one
  crate, one `parse(language, ...)` entry point).
- **`ParsedSource` carries the live `tree_sitter::Tree`.** This
  is `!PartialEq`, which means callers wanting hashable /
  comparable parse results compare on `green` and `kind_strings`
  instead. The trade-off is intentional: an LSP-shaped caller
  needs the live tree for incremental re-parse, and forcing
  them to re-parse to get it would defeat the point.
