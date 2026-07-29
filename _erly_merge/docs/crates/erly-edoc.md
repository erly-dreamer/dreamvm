# erly-edoc

Status: ready
Release: v0.1
Layer: 3 (std-only; no workspace dependencies)

## What this crate is

A scanner for legacy EDoc comment blocks in Erlang source.
Walks the source text, finds `%%` comment blocks, splits them
on `@<tag>` markers, and produces a typed value enumerating
each tag with its raw body text and source span. The output
gives doc-generators, LSP hover providers, and
documentation-completeness linters structured access to EDoc
tag content without re-implementing the line-by-line scanning
in `~/github/erlang/otp/lib/edoc/src/edoc_tags.erl`.

The crate is a *scanner*, not a *renderer*. It deliberately
does NOT:

- Parse XHTML / Markdown bodies (caller choice).
- Expand `{@module}` / `{@link}` / `{@version}` macros (those
  are EDoc-specific rendering decisions).
- Re-parse `@spec` / `@type` tag bodies into typed shapes
  (the EDoc spec grammar is a separate parser; deferred).
- Correlate tags with their adjacent function / module forms
  (callers do this via line-number proximity using
  `erly-erl-ast`'s form annos and our doc-section spans).

This split keeps the scanner small, honest, and matched to
its audience: tool builders who want to read what's in
the source comments without taking a position on how to
render it.

The OTP 27+ `-doc` attribute system supplants EDoc for
new code. This crate's domain is the legacy `%% @<tag>`
format that pervades existing Erlang codebases (every
stdlib module pre-OTP-27, every published rebar3 dep that
hasn't migrated). A sibling `erly-doc-attribute` crate
covering `-doc` attributes on forms is a future addition;
not in this crate's scope.

References:

- `~/github/erlang/otp/lib/edoc/src/edoc_tags.erl`:
  - `tags()` / `tag_names()` lines 83-119 -- the canonical
    closed set of 22 known tag names + aliases (`return`
    -> `returns`, `TODO` -> `todo`).
  - `scan_lines/2` lines 128-217 -- the canonical scanner;
    we mirror its tag-name-recognition rules
    (lowercase / uppercase / `_` / latin-1 high-byte; nonempty).
  - `aliases/1` line 109-111 -- the alias table.
- `~/github/erlang/otp/lib/edoc/src/edoc_extract.erl` --
  reference for how OTP correlates tag blocks with forms;
  v0.1 leaves correlation to callers.
- `~/github/erlang/otp/lib/edoc/doc/guides/chapter.md` --
  the EDoc user guide; tag semantics described there.

## Scope

### Crate-wide shape

```text
// Primary entry point. Input is a UTF-8 source string; output is a
// typed list of doc sections. The function is total (no Result).
pub fn extract_docs(source: &str) -> DocSections;

// Cheap format-detection probe per ADR 0018. Returns `true` when
// `source` contains at least one EDoc comment block with a recognised
// `@<tag>` marker or the bare `TODO:` shorthand (i.e. when
// `extract_docs` would return a non-empty sections vec).
// Suitable as a fast pre-filter before committing to a full scan.
pub fn probe(source: &str) -> bool;

pub struct DocSections {
    /// Each contiguous comment block that contained at least
    /// one EDoc tag, in source order. Comment blocks with no
    /// recognised tag are skipped (callers wanting raw
    /// comments use `erly-source` directly).
    pub sections: Vec<DocSection>,
}

pub struct DocSection {
    /// Line of the first `%%` line in this section (1-based).
    pub start_line: u32,
    /// Line of the last `%%` line in this section (1-based,
    /// inclusive). Equals `start_line` for single-line
    /// sections.
    pub end_line: u32,
    /// Free-form prose preceding the first tag in the
    /// section. Empty for sections that start with a tag
    /// marker.
    pub leading_body: String,
    /// Tags found within the section, in source order.
    pub tags: Vec<EdocTag>,
}

pub struct EdocTag {
    /// The known tag name, or `Unknown` for a tag whose name
    /// was not in the canonical set. Aliases (`return` ->
    /// `returns`, `TODO` -> `todo`) are normalised to their
    /// canonical name.
    pub name: TagName,
    /// The raw text following the tag marker, with
    /// continuation lines joined by `\n`. The opening line's
    /// body starts after the single separator char (space,
    /// tab, or `:`); continuation lines preserve the
    /// `%`-removed leading whitespace (each leading `%`
    /// becomes a space per `remove_percent_chars`), matching
    /// OTP's `scan_tag_lines` catch-all. An empty `%%`
    /// continuation line contributes `"  "` (two spaces).
    pub body: String,
    /// Source line of the `@<tag>` marker (1-based).
    pub line: u32,
}

pub enum TagName {
    Author,
    Copyright,
    Deprecated,
    Doc,
    Docfile,
    End,
    Equiv,
    Headerfile,
    Hidden,
    Param,
    Private,
    Reference,
    Returns,    // also matches `@return` (alias)
    See,
    Since,
    Spec,
    Throws,
    Title,
    Todo,       // also matches `@TODO` (alias)
    Type,
    Version,
    /// Unknown tag name preserved verbatim. EDoc itself
    /// emits warnings for these but does not fail; we
    /// surface them so callers can decide.
    Unknown(String),
}

impl TagName {
    /// Canonical lowercase tag-name string for known variants (e.g.
    /// `TagName::Returns` -> `"returns"`); `Unknown(s)` returns `s`
    /// verbatim, preserving case.
    pub fn as_str(&self) -> &str;
}
```

### Error type

`extract_docs` takes `&str`, which is already valid UTF-8. The entry
point is total: it returns `DocSections` directly with no `Result`
wrapper. The scanner does not fail on malformed tag content (an
unknown tag name surfaces as `TagName::Unknown(..)`; a tag with no
body surfaces as `EdocTag { body: "", .. }`). EDoc itself does not
fail on these either (it warns and continues).

No public error type at v0.1. A speculative `parse_bytes(&[u8])`
entry point (to match the format-crate pattern) would bring an
`EdocError::NotUtf8` variant with it; no caller reads raw file
bytes through this crate today.

### Behavioural guarantees

1. **Tag recognition mirrors `edoc_tags::scan_tag/_`.**
   Tag-name characters: ASCII lowercase / uppercase / `_`
   / digits (digits only after the first) / latin-1 high
   bytes (per `edoc_tags.erl` lines 149-171). Nonempty.
   The first non-name character after `@` ends the
   recognition; the body starts after a single space, tab,
   or `:`. OTP has two contexts with different new-tag
   rules: at block start (`scan_tag`) the initial char may
   be a letter, latin-1, OR `_`; inside an open tag
   (`scan_tag_lines`, lines 196-211) a new tag opens only
   on `@`+LETTER (or a `TODO:` line) -- no `_` arm, no digit
   arm -- so `@_foo` / `@9x` / bare `@` / `@@` are body text
   when a tag is already open.
2. **Aliases normalised.** `@return` -> `Returns`,
   `@TODO` -> `Todo`. The canonical name is what the
   `TagName` enum carries.
3. **All `%`-prefixed lines are EDoc-eligible.** OTP's
   `edoc_extract:remove_percent_chars/1` (lines 534-536)
   replaces each leading `%` with a space regardless of
   count; `scan_lines` then strips the resulting leading
   whitespace and looks for tag markers. `%`, `%%`, and
   `%%%` are processed identically.
4. **Comment-block boundaries.** A "block" is a sequence
   of consecutive `%`-prefixed lines with no intervening code
   or blank line. Non-comment lines and blank lines close the
   open block. EDoc itself uses this rule
   (`edoc_extract.erl::find_doc/_`).
5. **Tag bodies preserve internal newlines.** A `@doc`
   spanning 5 lines surfaces as a 5-line body with `\n`
   separators after the `%`-prefix strip; callers wanting
   single-paragraph rendering join newlines themselves.
6. **`Unknown` tag names preserved verbatim.** Caller
   gets the raw name string; we do not normalise case
   or strip suffixes.

## Out of scope

### Out of domain

- **XHTML / Markdown rendering.** Tag bodies are raw
  text. Callers that want rendered HTML / Markdown
  apply their own renderer; EDoc itself layers
  `edoc_layout` on top of the scanner for that.
- **Macro expansion.** `{@module}`, `{@link M:F/A}`,
  `{@version}`, etc. are EDoc-rendering features.
  Bodies surface with the macro-call text intact.
- **`@spec` / `@type` body grammar.** EDoc has its own
  spec mini-grammar (loosely based on the Erlang type
  syntax but not identical to the abstract format),
  implemented as a separate yecc parser
  (`edoc_parser.yrl`). This crate is a scanner that
  surfaces raw tag text; typed body parsing is a
  separate parser domain that belongs in its own crate.
- **Form correlation.** Matching `function`-level tag
  blocks with their adjacent function form is line-
  number proximity work the caller does via
  `erly-erl-ast` annos + our `start_line` /
  `end_line` spans.
- **`@docfile` / `@headerfile` resolution.** Following
  these references to load external content is
  filesystem work outside this crate's mandate.
- **OTP 27+ `-doc` attributes.** The wire shape is
  different (an attribute carrying a binary or markdown
  atom, not a comment block). A separate
  `erly-doc-attribute` crate is the natural home; this
  crate's domain is the legacy `%% @<tag>` format.
- **Salsa, async, logging.** Sans-io per ADR 0002.

### Deferred (with engineering reason)

- **`@param` / `@returns` body splitting (speculative
  ergonomics).** EDoc's `@param Name body` convention
  has a name-then-body shape. v0.1 surfaces the whole
  body as `String` with the leading name word inline.
  The first whitespace-delimited token is the name;
  callers split in one line. A typed `(Name, Body)`
  shape is sugar on an already-complete surface.

## Definition of done for v0.1

- `DocSections`, `DocSection`, `EdocTag`, `TagName`
  types with the documented fields.
- `extract_docs` entry point implemented; total over
  its input.
- `extract_docs` entry point is total (no `Result`; `&str` input
  is already valid UTF-8 -- see error-type notes above).
- `probe(source: &str) -> bool` implemented per ADR 0018;
  returns `true` when `extract_docs` would produce a non-empty
  sections vec. Tested in `tests/scanning.rs` (4 cases:
  empty source, no tags, tag present, unknown tag present).
- `TagName::as_str` returns the canonical lowercase
  name for each known variant.
- Aliases (`@return` -> `Returns`, `@TODO` -> `Todo`)
  normalise correctly; tested.
- Unit tests cover:
  - empty source -> empty `sections`
  - source with no `%%` comments -> empty
  - source with `%%` comments but no tags -> empty
  - single `%% @doc body` -> one section, one tag
  - multi-line `%% @doc body / %% continued` -> tag
    body has both lines joined with `\n`
  - module-header style: `%%% header / %%% @author X
    / %%% @copyright Y` (the triple-`%` case -- skipped)
  - function-header style: `%% @doc foo / %% @spec
    foo() -> ok` -> one section with two tags
  - block boundaries: two `%%` blocks separated by a
    blank line -> two sections
  - block boundaries: two `%%` blocks separated by
    code -> two sections
  - alias normalisation: `@return body` -> `Returns`;
    `@TODO body` -> `Todo`
  - unknown tag: `@made_up body` -> `Unknown("made_up")`
  - opening-line body keeps post-separator text verbatim;
    continuation lines preserve `%`-removed leading
    whitespace (empty `%%` -> `"  "`)
  - `@_foo` in a continuation stays body text (no spurious
    `Unknown("_foo")`); `@_foo` as the first marker is a tag
  - tag with no body: `@hidden` -> `body: ""`
  - latin-1 / non-ASCII body characters preserved
- Real-fixture tests against committed `.erl` files
  under `crates/erly-edoc/tests/fixtures/`:
  - hand-rolled `comprehensive_edoc.erl`: 38 comment
    sections, 153 tags total (152 `@`-prefixed comment lines
    plus one bare `TODO:` line). Eighteen distinct `@` names:
    @author, @copyright, @deprecated, @doc, @equiv, @example,
    @hidden, @made_up (Unknown), @param, @private, @return,
    @returns (alias of @return), @see, @since, @spec, @throws,
    @todo, @version. Plus the bare `TODO:` shorthand.
    Verifies triple-percent banner is correctly skipped.
    Maintain manually.
  - hand-rolled `simple_edoc.erl` exercising the
    full tag vocabulary
  Both fixtures are committed and maintained manually;
  `cargo xtask gen-edoc-fixtures` reports this and exits
  cleanly (no ~/github/ deps needed).
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`.
- All five workspace gates green.
- Scope-doc Status set to `ready`; per-crate at-a-glance
  row in `02-roadmap.md` updated.

## Trust model

Per format-crate tier. Inputs are user-supplied source
text from the user's own toolchain. No DoS hardening.

## Performance budget

- **Workload.** Per-source-file. Typical sizes range
  from <100 lines (a small utility) to several thousand
  lines (a heavy stdlib module).
- **Budget.** Under 500 microseconds per `extract_docs`
  call on a typical ~500-line source. Linear in source
  size; no quadratic behavior. Bare `TODO:` markers are
  parsed from borrowed slices, and reconstructed comment-prefix
  whitespace is appended in pre-reserved chunks. Completed
  blocks transfer their accumulated prose and tags directly
  into the result without cloning tag bodies.
- **Benchmarks.** Deferred per ADR 0015. Trigger is a
  workload that scans hundreds of source files per
  second.

## Test strategy

- **Unit tests** (`tests/scanning.rs`,
  `tests/tag_names.rs`, `tests/blocks.rs`): per the
  DoD bullet list.
- **Real fixtures** (`tests/realfixture.rs`, 27 tests):
  per-tag presence for every recognised and Unknown tag name
  against `comprehensive_edoc.erl` (15 tests: section-count
  floor, triple-percent-banner exclusion, @doc, @deprecated,
  @equiv, @private, @todo, @spec, @param, @returns, @return
  alias normalisation, @throws, @hidden, @see, @author,
  @since, @version, @made_up Unknown, total-tag-count
  assertion); banner exclusion, alias normalisation, and
  tag-vocabulary spot-checks against `simple_edoc.erl`
  (12 tests: @return alias, uppercase @TODO alias,
  Unknown tag, @spec, @param, and edge-case assertions).
- **No differential oracle.** Running OTP `edoc:files/1`
  and comparing tag counts would conflate scanning with
  EDoc's higher-level semantics (EDoc filters on doc-
  comment shape and may drop tags we surface as Unknown).
  Property tests + per-shape unit tests + the committed
  real fixtures are sufficient. (ADR 0008 names the
  differential-oracle discipline for format / protocol
  crates; this crate is a source-text scanner, outside
  that domain. ADR 0010's view-crate carve-out does not
  apply either -- view crates walk already-decoded values.)

## Runtime stance

`Send + Sync + 'static`; sans-io per ADR 0002.
Std-only; no erly-* dependencies.

## Open questions

1. **`-doc` attribute companion.** OTP 27+ migration
   to `-doc(...)` attributes is real. A `erly-doc-
   attribute` crate over `Form::WildAttribute { name:
   "doc" / "moduledoc", value, .. }` from
   `erly-erl-ast` is the obvious next step. A tool
   builder wanting unified-doc reading across both
   legacy `%%` and OTP 27+ `-doc` formats would reach
   for this sibling.
2. **Form correlation helper.** A future
   `correlate_docs(module: &Module, sections:
   &DocSections) -> HashMap<FunRef, &DocSection>`
   would do the line-proximity matching callers
   currently DIY. v0.1 leaves it to callers; the
   caller-side line-number match is two lines of code.
   Speculative ergonomics until multiple callers
   independently implement it.
3. **EDoc spec / type grammar parser.** Bodies of
   `@spec` and `@type` tags carry typed shapes
   distinct from the abstract format. Recorded as
   out-of-domain above: a separate parser
   (`edoc_parser.yrl` is the grammar) belongs in its
   own crate, not in this scanner.

## Notes on design choices

- **One entry point, source-string input.** EDoc's
  scanning is a stateless walk over source text; the
  simplest API is `extract_docs(source) -> sections`.
  No file-path argument, no filesystem access.
- **`TagName` as enum, not String.** The known set
  is closed by `edoc_tags::tag_names/0`. Callers
  pattern-matching against `TagName::Doc` get
  type-system support; `Unknown(String)` is the
  catch-all.
- **Body as `String`, not parsed.** Callers that
  want XHTML / Markdown render layer their own.
  Surfacing the raw text is the honest scanner-
  level contract.
- **No form correlation in scope.** EDoc itself does
  this work in `edoc_extract.erl` via line-number
  proximity. Lifting it here would require taking a
  `Module` argument and coupling the scanner to the
  abstract format reader; the caller-side line-
  number match is two lines of code and gives
  callers freedom to decide what counts as
  "adjacent."
