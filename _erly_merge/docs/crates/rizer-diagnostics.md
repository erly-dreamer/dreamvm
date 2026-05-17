# rizer-diagnostics

Status: ready
Release: v0.1
Layer: 2 (see xtask layer map)

## What this crate is

Shared diagnostic data model for the rizer toolbox. Defines the
shape every analysis-flavoured crate emits when surfacing a
finding -- a typed `Diagnostic` value carrying severity, a
machine-routable `DiagnosticCode`, an operator-facing message,
optional source `Span`, and zero or more secondary `note` spans.
Plus a plain-text renderer suitable for CLI output. No salsa, no
async, no I/O (ADR 0002).

This is the first crate of phase 10 (analysis tier). The forcing
function is composability: without a shared shape, every analyzer
invents its own `Finding` enum, and downstream consumers (CLI
formatters, IDE bridges, suppression layers, severity
aggregators) end up writing one adapter per analyzer. Locking
the shape early lets `rizer-hcr-safety`, `rizer-callgraph`,
`rizer-types`, and future linters compose without per-pair glue.

The shape is **rizer-native, not LSP**. The roadmap's open
question #2 (resolved here) asked whether to adopt the
`lsp-types` `Diagnostic` directly or define our own. Reasons we
chose our own:

- LSP `Diagnostic` is a JSON-RPC wire type carrying
  `Range { start: Position { line, character }, end: ... }`,
  string URIs, and a numeric severity enum. Matching it would
  force every analysis crate to either build a `LineMap`
  upfront or drag a `tower-lsp`-flavoured dep tree through the
  workspace.
- Most consumers (CLI checkers, batch analyzers, suppression
  filters, doc generators) are not LSP servers. Forcing every
  analysis output through LSP types pays a tax for a minority
  case.
- Projection from a rizer `Diagnostic` to an LSP `Diagnostic`
  is straightforward and lives one layer up (a future
  `rizer-lsp-bridge` adapter, or consumer code). Going the
  other direction would not be.

`Span` carries a byte range plus an opaque `FileId`. Consumers
own the `FileId -> path/contents` mapping (think rust-analyzer's
`FileId` model). Byte ranges are the lowest-common-denominator
location shape -- rizer-source already speaks them, and
rizer-erl-ast / rizer-core-erlang `Anno` payloads can be lowered
to one when the consumer wants location reporting.

## Scope

Single crate exposing seven types (`Diagnostic`, `DiagnosticNote`,
`Severity`, `DiagnosticCode`, `Span`, `ByteRange`, `FileId`), a
`FileResolver` trait with a `NoSourceResolver` default impl, and a
`render_compact` renderer.

### Public API

```text
/// One diagnostic emitted by an analyzer.
///
/// `code` is the stable, machine-routable identifier; `message`
/// is the operator-facing prose. `primary_span` locates the
/// finding in source when a location is available; `notes`
/// carry related secondary spans (e.g. "the conflicting
/// definition is here").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: DiagnosticCode,
    pub message: String,
    pub primary_span: Option<Span>,
    pub notes: Vec<DiagnosticNote>,
}

/// One related-information entry attached to a diagnostic.
///
/// Mirrors LSP's `DiagnosticRelatedInformation`. Used for
/// "see also" pointers ("the conflicting export was declared
/// here", "the callback contract is defined here").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticNote {
    pub message: String,
    pub span: Option<Span>,
}

/// Severity ordering, increasing.
///
/// `Hint < Note < Warning < Error`. Rendering and aggregation
/// rely on this ordering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    /// Refactoring / cleanup suggestion. Lowest priority;
    /// non-promoting in any aggregation.
    Hint,
    /// Informational; provides context. Used for skipped checks
    /// and "no problem detected, but here is what we observed."
    Note,
    /// Likely problem; operator review recommended.
    Warning,
    /// Definite problem the analyzer is confident about.
    Error,
}

/// Stable machine-routable identifier for a diagnostic.
///
/// Two-part: `namespace` identifies the producing analyzer
/// (`"hcr-safety"`, `"callgraph"`, `"unused-export"`); `slug`
/// is the analyzer-internal kind (`"export-removed"`,
/// `"unreachable-clause"`). Rendered as `"namespace/slug"` in
/// human output. Both fields are `&'static str` so codes are
/// allocation-free at construction.
///
/// The string forms are part of the public contract: tools
/// suppress, route, or filter diagnostics by code, and renaming
/// a code is a breaking change for those tools.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DiagnosticCode {
    pub namespace: &'static str,
    pub slug: &'static str,
}

impl DiagnosticCode {
    pub const fn new(namespace: &'static str, slug: &'static str) -> Self;
}

impl std::fmt::Display for DiagnosticCode {
    /// Renders as `"namespace/slug"`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result;
}

/// A source-text byte range tagged with an opaque file identity.
///
/// `range` is half-open `[start, end)` measured in UTF-8 bytes
/// from the start of the file's bytes. `file` is opaque -- the
/// consumer maintains the `FileId -> path/contents` mapping and
/// passes a resolver to the renderer. This keeps rizer-diagnostics
/// free of any opinion about how files are loaded, hashed, or
/// addressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Span {
    pub file: FileId,
    pub range: ByteRange,
}

/// Half-open `[start, end)` byte range. Defined here rather than
/// reused from rizer-source so the analysis tier does not pull
/// rizer-source's tree-sitter dep tree through every analyzer.
/// Conversion is a trivial field copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ByteRange {
    pub start: u32,
    pub end: u32,
}

/// Opaque file identity. Numeric, consumer-managed.
///
/// Tools maintaining several files (e.g. comparing two BEAM
/// pairs, walking a project tree, indexing an OTP release) keep
/// their own `FileId -> path/contents` map. The renderer takes
/// a resolver trait object to look the path up at render time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileId(pub u32);

/// Plain-text renderer. Compact one-line form; suitable for CLI
/// output and grep-friendly logs.
///
/// Format: `severity[code] message  --> path:line:col` when a
/// span is present; `severity[code] message` otherwise. Notes
/// render on subsequent indented lines.
pub fn render_compact(
    diag: &Diagnostic,
    resolver: &dyn FileResolver,
) -> String;

/// Resolver invoked by renderers to translate `FileId` into a
/// path string and (optionally) a `LineMap` for line/column
/// projection.
pub trait FileResolver {
    /// The display path for `id`. Returned even when the file is
    /// no longer on disk; the renderer never reads bytes itself.
    fn path(&self, id: FileId) -> Option<&str>;

    /// Project a byte offset into a 1-based (line, column)
    /// pair. Implementors back this with their own line-start
    /// table (typically rizer-source's `LineMap`). Returning
    /// `None` is acceptable when the resolver has no source for
    /// that file -- the renderer falls back to byte offsets.
    fn line_column(&self, id: FileId, byte_offset: u32) -> Option<(u32, u32)>;
}
```

A trivial `NoSourceResolver` is provided for the common case
where no per-file source is available (e.g. binary-only
analysis): `path` always returns `None`, `line_column` always
returns `None`, and the renderer prints byte offsets.

### Conventions

- Codes are stable strings. Treat renaming a code the same as
  renaming a public function.
- `primary_span = None` is allowed and common -- analyzers
  comparing two BEAM bytes have nothing source-shaped to point
  at.
- Severity is per-diagnostic and orthogonal to the analyzer's
  notion of overall verdict. Aggregating "the worst severity in
  this set" is a one-liner; aggregating into an
  analyzer-specific verdict (e.g. `rizer-hcr-safety::Verdict`)
  stays in the producing crate.

## Out of scope

### Out of domain

- **LSP wire types.** Not the same shape; see "What this crate
  is" for the rationale. A future `rizer-lsp-bridge` projects
  rizer `Diagnostic` to LSP `Diagnostic`; that bridge is not
  this crate.
- **Suppression / filtering policy.** Whether to honour
  `% rizer:ignore` comments, `eslint-disable`-style pragmas, or
  YAML config files is a consumer concern. The diagnostic
  shape is the substrate; suppression sits one layer up.
- **Severity aggregation.** A `worst_of(&[Diagnostic])` helper
  is one line of consumer code (`iter().map(.severity).max()`).
  Per-analyzer verdicts (rizer-hcr-safety's `Verdict`) carry
  analyzer-specific semantics that do not belong here.
- **File loading.** No path canonicalisation, no `&Path`
  arguments, no `std::fs`. `FileId` is opaque; the renderer
  asks the resolver. ADR 0002.
- **Salsa, async, logging.** ADRs 0002 and 0003.
- **Span construction from source.** Computing a byte range
  from a tree-sitter node, an absform line number, or a Core
  Erlang `Anno` is the producing crate's responsibility. We
  define the wire shape; we do not lower into it.
- **Multi-language locale.** Messages are operator-facing
  English. Localisation is an application-tier concern when it
  earns its place; v0.1 ships English only.

### Deferred (with engineering reason)

- **Source-quoting renderer (`render_with_source`).** The
  rustc-style multi-line renderer that quotes the offending
  source line with a caret marker is in-domain but pushes a
  surface area that needs ergonomics design (line-wrapping
  policy, tab handling, multi-byte character width, terminal
  width detection). v0.1 ships the compact one-line renderer
  only. *Engineering reason:* the consumer-facing ergonomics of
  multi-line rendering need at least one real CLI consumer
  (rizer-explorer post-callgraph) to iterate against; designing
  it in advance risks shipping a renderer no one likes.
- **JSON / SARIF serialisation.** A `serde::Serialize` impl on
  `Diagnostic` and a SARIF projection are obvious next steps
  for batch tooling and CI integrations. v0.1 deliberately
  omits the `serde` feature so the foundation crate stays
  dependency-free; lands when the first consumer needs it.
  *Engineering reason:* introducing a `serde` feature flag is
  cheap, but the SARIF projection has a non-trivial schema
  surface that needs a forcing consumer.
- **`Span` line/column carry-along.** The current shape stores
  byte offsets only; consumers convert at render time via the
  resolver. An eager `LineColumn` cache on `Span` would shrink
  hot-loop renders but bloats the type for analyzers that
  never render. *Engineering reason:* the renderer is the only
  caller that needs line/column today; deferring keeps `Span`
  cheap to construct and copy.
- **Severity policy override.** Some tools want to promote
  warnings to errors (`-Werror`-style). v0.1 leaves that to
  consumer code (a one-liner: `diag.severity = max(s, Warning)`).
  Lands as a helper if a consumer earns it. *Engineering
  reason:* trivially expressible in consumer code; abstracting
  prematurely.
- **Cross-file primary spans.** A `Diagnostic` with a primary
  span in file A and notes in files B / C is supported; a
  primary span that *spans* two files (the comparison case in
  rizer-hcr-safety) is not. v0.1 represents that case as a
  primary span in one file with notes in the other. *Engineering
  reason:* multi-file primary is a comparator-specific shape;
  the notes pattern carries the same information.

## Definition of done for v0.1

- `Diagnostic`, `DiagnosticNote`, `Severity`, `DiagnosticCode`,
  `Span`, `ByteRange`, `FileId` types implemented as documented.
- `FileResolver` trait + `NoSourceResolver` no-op implementation.
- `render_compact` plain-text renderer.
- `rizer-hcr-safety` refactored to expose its findings as
  `Diagnostic` values via a `to_diagnostics()` accessor on
  `SafetyReport`. The typed `Finding` / `FindingKind` types
  remain (they carry crate-specific structured payloads
  Diagnostic does not generalise -- e.g. `BTreeSet<Pid>`,
  `ChangeConfidence`, `FunctionSpecDiff`); `Diagnostic` is the
  uniform projection. Severity mapping documented in the
  hcr-safety scope doc: `Info` and `Safe` -> `Note`, `Risky` ->
  `Warning`, `Unsafe` -> `Error`. Each `FindingKind` variant
  maps to a stable `DiagnosticCode` slug under namespace
  `"hcr-safety"`. The kinds enum stays the canonical typed
  shape; the diagnostic projection is the lossy uniform shape.
- Layer 2 entry in `crates/xtask/src/main.rs::layer_map`.
- All five gates green (`cargo build --workspace`,
  `cargo test --workspace`,
  `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo fmt --check --all`,
  `cargo xtask check-layers`).
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are values constructed by other rizer crates --
analyzers calling `Diagnostic { ... }`. No user-supplied bytes
flow through this crate. The renderer takes a `&dyn FileResolver`
which can return arbitrary strings; the renderer's contract is
that it does not panic or allocate unboundedly on any input the
resolver returns. ADR 0002 rules out I/O at this layer; the
resolver is how consumers extend rendering with their own
source-loading policy.

## Performance budget

- Workload: analysis-tier crates produce diagnostics in tight
  loops (one per finding; per-analysis counts range from a
  handful for HCR safety to thousands for a project-wide xref
  pass). Construction is the hot path; rendering is cold and
  one-shot.
- Budget: `Diagnostic` construction allocates only the message
  `String` and the `notes` `Vec`. `DiagnosticCode` and `Span`
  are `Copy`. `Severity` is a `u8`-sized enum. No ambient
  global state, no thread-locals, no allocator hooks.
  `render_compact` allocates one `String` per call.
- Benchmarks: deferred at v0.1 -- the operations are
  individually trivial (struct construction, `format!` calls)
  and there is no hot loop in this crate to benchmark. The
  load-bearing perf work happens in the producing analyzers.
  *Engineering reason for deferral:* nothing in this crate has
  a workload that a Criterion bench would meaningfully measure;
  consumer-tier benches (in rizer-callgraph etc.) are where
  diagnostic-construction overhead surfaces.

## Test strategy

- **Unit tests.** Per-type round-trip and ordering invariants
  (`Severity::Hint < Severity::Note < ...`); `DiagnosticCode`
  display format; `ByteRange` construction; `FileId` equality.
- **Renderer golden tests.** `render_compact` on representative
  diagnostics: with and without `primary_span`, with and
  without notes, with all four severities, with a resolver
  that has line/col data and one that does not. Outputs
  pinned in `tests/render_compact.rs`.
- **`NoSourceResolver`.** Asserts the renderer falls back to
  byte-offset reporting when the resolver returns `None` for
  both `path` and `line_column`.
- **No real fixtures, no oracle.** This crate is not a format
  reader. ADR 0008 explicitly applies to format / protocol
  crates; the diagnostic type is rizer-internal and has no OTP
  counterpart to differentially compare against.
- **Property tests.** `Diagnostic { severity: Severity::Error,
  notes: vec![] }` round-trips through `render_compact` such
  that the rendered output contains the code's display form
  and the message verbatim.

## Runtime stance

Sans-io per ADR 0002. Pure data + a pure renderer. No salsa
(ADR 0003). Std-only at v0.1 -- the public surface does not
use any identity types yet, so `rizer-symbols` is not pulled
in. The layer rule permits adding it without crossing into a
higher layer if a future shape (e.g. an embedded `ModuleRef`
on `Diagnostic`) earns it. `#![forbid(unsafe_code)]`. No panics
on any input the type system permits; all inputs are
Rust-constructed values.

## Open questions

1. **`DiagnosticCode` representation.** v0.1 uses
   `(namespace: &'static str, slug: &'static str)`. The
   alternative is a single `&'static str` with a
   "namespace/slug" convention. The struct form makes
   namespacing explicit at construction (typo-resistant) and
   leaves room for future fields (deprecation marker, default
   severity, doc URL) without a breaking change. Open question
   only in the sense that a consumer needing JSON
   serialisation will want to settle on the string projection;
   v0.1 ships with `Display` returning `"namespace/slug"`.
2. **`FileResolver` lifetime.** The trait takes `&self` and
   returns `Option<&str>` for path. Resolvers that hand out
   borrowed strings from an interner or static table work
   cleanly; resolvers that build paths on the fly (formatting
   a virtual path from a tarball entry plus member name) must
   either heap-allocate and store the result somewhere
   `&self`-borrowable (an internal `RefCell<HashMap<...>>` or a
   long-lived field) or pre-compute paths at construction time.
   v0.1 punts -- a renderer-layer "owned-string" variant lands
   when a consumer surfaces the need. The current shape is a
   conscious bet that interned/static paths cover the common
   case; if a future format-on-the-fly consumer surfaces, an
   alternative `path_owned(&self, FileId) -> Option<String>`
   default method on the trait is the smallest fix.
3. **`Span` line/column representation.** Byte offsets are
   universal but require source bytes at render time to project
   to line/column. An alternative is to carry both eagerly. v0.1
   chose byte-only for a smaller `Span` (16 bytes) and to keep
   construction allocation-free; promote to a richer shape if a
   consumer benchmarks rendering as the bottleneck.
4. **Cross-version `DiagnosticCode` stability.** Once we have
   external consumers, a code rename is a breaking change for
   tools that suppress by code. Pre-1.0 we are free to rename;
   the open question is what stability commitment the post-1.0
   contract makes. ADR 0007 is the framing; the diagnostic-code
   policy lands as part of that work.
5. **Optional `category` axis.** rustc carries diagnostic
   categories (lint group, warning category) orthogonal to
   severity. v0.1 omits this -- the namespace half of
   `DiagnosticCode` already provides analyzer-level grouping.
   Promote to a real field if a consumer needs the distinction
   (e.g. an LSP bridge that wants to map to `tags: Vec<DiagnosticTag>`).

## Notes on design choices

Four load-bearing decisions:

- **Two-part code, not single string.** A typed
  `DiagnosticCode` makes namespacing explicit at construction
  and lets future fields (deprecation, doc URL) land without
  breaking callers. The cost is a tiny struct instead of a
  bare `&'static str`; the upside is a hard-to-typo public API.
- **Opaque `FileId`, resolver-shaped renderer.** Putting source
  loading behind a trait keeps the foundation crate
  dependency-free and lets tools manage their own file
  identity (deduping content-hashed bytes, virtual files for
  in-memory analysis, tarball-internal paths). Coupling to
  `&Path` would force consumers to materialise paths even when
  the underlying source is bytes-from-a-BEAM-chunk.
- **Migration via `to_diagnostics()`, not enum collapse.** The
  hcr-safety refactor adds `to_diagnostics()` rather than
  replacing `FindingKind`. Reasoning: `Diagnostic.message:
  String` is the lossy projection; the structured kind enum is
  the rich shape consumers reach for when they need to walk
  the typed payload (per-purge `Pid` sets,
  `ChangeConfidence` levels, embedded `FunctionSpecDiff`
  values). Both shapes have a long-term home; `Diagnostic` is
  the cross-analyzer wire shape, not the only shape.
- **`Vec<Diagnostic>` from `to_diagnostics()`, not an
  iterator.** Eager allocation chosen because finding counts
  per analysis are small (single digits to low hundreds for
  rizer-hcr-safety; low thousands at the upper bound for a
  project-wide xref pass), the allocation is one-shot, and the
  ergonomics of `Vec` are noticeably nicer than threading a
  borrowed iterator through CLI / test code. An iterator form
  lands when a consumer's allocation budget makes it
  necessary; the same shape applies to future analyzer
  projections (e.g. rizer-callgraph's `to_diagnostics()`).
