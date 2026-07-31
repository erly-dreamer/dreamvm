# erly-exdoc

Status: ready
Release: v0.1
Layer: 3 (uses `erly-source`)

## What this crate is

A scanner for ExDoc module attributes in Elixir source. Parses
the source via `erly-source` (tree-sitter-elixir) and walks
the resulting tree for the four documentation-bearing module
attributes -- `@doc`, `@moduledoc`, `@typedoc`, `@spec` --
producing a typed list of attribute records with their argument
text and source span. The output gives doc-generators, LSP
hover providers, and documentation-completeness linters
structured access to ExDoc-bearing attributes without
re-implementing the tree-sitter walk.

The crate is a *scanner*, not a *renderer*. It deliberately
does NOT:

- Parse Markdown bodies (the canonical Elixir doc body format
  is Markdown; rendering is caller choice).
- Expand sigils (`~S"..."`, `~s"..."`) or interpolation (`#{...}`)
  in string literals -- the raw inner text is what we surface.
- Process escape sequences (`\n`, `\"`, ...) inside string
  literals.
- Re-parse `@spec` type signatures into typed shapes (the
  Elixir type grammar is a separate parser; deferred).
- Correlate `@doc` / `@spec` attributes with their adjacent
  `def` / `defmacro` / `deftype` form (callers do this via
  line-number proximity using the attribute's `start_line`
  and any AST view they have of the surrounding module).
- Recognise `@callback`, `@macrocallback`, `@opaque`, `@type`,
  `@behaviour`, or any other module-attribute call -- the v0.1
  scope is the four documentation-bearing attributes named in
  the caller profile.

This split keeps the scanner small, honest, and matched to
its audience: tool builders who want to read what's in the
doc attributes without taking a position on how to render them.

The Elixir analogue of EDoc's `%% @<tag>` comment shape is the
`@<name>(...)` module-attribute call; this crate is to ExDoc
what `erly-edoc` is to EDoc. The surface intentionally
diverges in shape -- attribute calls live in the AST, comment
blocks live in the source text -- so the typed output is
"flat list of attributes" rather than "list of comment
sections each carrying multiple tags."

References:

- `tree-sitter-elixir` grammar (vendored via the `tree-sitter-elixir`
  crate, version pinned in workspace deps). The canonical AST
  shape for an attribute call is
  `unary_operator(@) > call(identifier=<name>, arguments=...)`
  at the body of a `defmodule` `do_block`.
- `~/github/elixir-lang/elixir/lib/elixir/lib/module.ex`
  -- the canonical Elixir-side definition of which module
  attributes are recognised and what their argument shapes are.
- ExDoc user guide: <https://hexdocs.pm/ex_doc/readme.html>
  describes the documented module-attribute conventions.

## Scope

### Crate-wide shape

```text
// One entry point. Input is UTF-8 Elixir source; output is a
// typed list of doc attributes. The function is total (no Result).
pub fn extract_docs(source: &str) -> DocAttributes;

pub struct DocAttributes {
    /// Each documentation-bearing module-attribute call, in source
    /// order. Calls of other names (`@behaviour`, `@callback`,
    /// arbitrary user-defined attributes) are skipped.
    pub attributes: Vec<DocAttribute>,
}

pub struct DocAttribute {
    /// The attribute name. Always one of the four recognised
    /// names; unrecognised attributes are not surfaced.
    pub name: AttributeName,
    /// The shape of the attribute's argument.
    pub body: AttributeBody,
    /// Source line of the `@` marker (1-based).
    pub start_line: u32,
    /// Source line of the last byte of the attribute call
    /// (1-based, inclusive). Equals `start_line` for single-
    /// line attributes.
    pub end_line: u32,
    /// Byte range of the full `unary_operator` node (from the
    /// `@` through the last byte of the argument).
    pub span: ByteRange,
}

pub enum AttributeName {
    Doc,
    Moduledoc,
    Typedoc,
    Spec,
}

impl AttributeName {
    /// Canonical lowercase name string (e.g.
    /// `AttributeName::Doc` -> `"doc"`).
    pub fn as_str(&self) -> &str;
}

pub enum AttributeBody {
    /// String-literal argument: `@doc "text"`, `@moduledoc """heredoc"""`,
    /// `@typedoc 'charlist'`. Content of the literal with quotation
    /// delimiters stripped; heredocs are surfaced with their leading
    /// indentation removed per Elixir's heredoc rules. Escape
    /// sequences (`\n`, `\"`, `\x41`, ...) are NOT processed --
    /// callers wanting interpreted text apply their own pass.
    /// Sigils (`~S"..."`, `~s"..."`) fall through to `Other` because
    /// the sigil modifier may change interpretation.
    String(String),
    /// `@doc false` / `@moduledoc false` -- the canonical
    /// "hide this from generated documentation" shape per ExDoc
    /// convention. The atom `true` does NOT map here (rare and
    /// not part of the convention); it surfaces as `Other("true")`.
    Hidden,
    /// Anything else: keyword lists (`since: "1.0"`,
    /// `deprecated: "..."`), `@spec` type signatures (binary_operator
    /// with `::` operator), complex expressions, sigils, ad-hoc shapes.
    /// Raw source slice of the argument expression, leading
    /// whitespace stripped.
    Other(String),
}
```

`ByteRange` is `erly_source::ByteRange`.

### Error type

`extract_docs` takes `&str`, which is already valid UTF-8. The entry
point is total: it returns `DocAttributes` directly with no `Result`
wrapper. If the source has parse errors (tree-sitter recovers via
`ERROR` / `MISSING` nodes), the scanner returns whatever
recognisable attribute calls were parsed and silently skips the
malformed regions. Callers wanting parse-error diagnostics use
`erly_source::parse(Language::Elixir, source).errors` directly.

`DocAttribute::span` and the sibling span fields are
`erly_source::ByteRange`s, re-exported at this crate's root
(`pub use erly_source::ByteRange;`) so a caller reading a span needs no
direct `erly-source` dependency to name it.

No public error type at v0.1. If a `parse_bytes(&[u8])` entry point
is added in a future release (to match the format-crate pattern), an
`ExdocError::NotUtf8` variant would be added alongside it.

### Behavioural guarantees

1. **Attribute recognition is closed.** Only `@doc`,
   `@moduledoc`, `@typedoc`, `@spec` produce records. Other
   `@<name>` attributes -- including `@callback`, `@type`,
   `@behaviour`, user-defined ones -- are skipped silently.
   The closed set is the v0.1 scope, not a recognition gap.
2. **String literal classification.** A `string` node (either
   `"..."` or `"""..."""`) or a `charlist` node (`'...'`)
   directly inside the `arguments` produces
   `AttributeBody::String`. The content is the concatenated
   `quoted_content` children with delimiters stripped.
   Heredoc indentation is removed per Elixir's rule (the
   indentation of the closing `"""` is stripped from each
   line; this is what the Elixir compiler itself does).
   Sigils (`~S"..."`, `~s"..."`) fall through to `Other` because
   the sigil modifier may change interpretation.
   Note: tree-sitter-elixir parses `'...'` charlist literals as
   `charlist` nodes, which the scanner classifies as
   `AttributeBody::String`. However, the Elixir compiler (verified
   against the pinned Elixir toolchain) rejects
   charlist-bodied doc attributes via `Module.preprocess_attribute/2`
   with an `ArgumentError`. This shape is syntactically
   reachable in source but compiler-invalid in practice. The scanner
   stays honest about what is in the source; the real-fixture does
   not contain charlist-bodied doc attributes.
3. **Hidden form classification.** `@doc false` or
   `@moduledoc false` produces `AttributeBody::Hidden`. The
   recognition is by the literal `atom` node with value
   `false`; `@doc :false` (explicit colon-form) also matches.
   `@doc true` does NOT map here (not the canonical
   convention); it falls through to `Other("true")`.
4. **Other classification.** Anything else inside the
   `arguments` produces `AttributeBody::Other` carrying the
   raw source slice of the argument(s), leading and trailing
   whitespace stripped, internal whitespace preserved.
5. **Nested-module handling.** `defmodule A do defmodule B do
   @doc "..." def f, do: ... end end` produces one
   `DocAttribute` per `@doc` regardless of nesting depth. The
   scanner does not record which module the attribute belongs
   to; callers correlate by source-line proximity to
   surrounding `defmodule` calls.
6. **Outside-module attribute handling.** Attribute calls
   outside any `defmodule` (top-level `@doc "..."` directly
   in the source) are surfaced. The Elixir compiler would
   reject these at compile time, but the scanner is honest
   about what is in the source; caller-side validation can
   filter if it wants.
7. **`ERROR` / `MISSING` resilience.** Tree-sitter's error
   recovery is trusted; the scanner walks the recovered tree
   and emits records for any complete attribute calls. The
   record's span and lines reflect the recovered node.

## Out of scope

### Out of domain

- **Markdown rendering of doc bodies.** The canonical Elixir
  doc body is Markdown. Rendering is a caller concern;
  EDoc itself layers `edoc_layout` on top of its scanner
  for the analogous role.
- **Sigil interpretation.** `~S"..."`, `~s"..."`,
  `~r/.../`, etc. fall through to `Other` because the sigil
  modifier changes interpretation rules; honest scanner-
  level output is the raw source slice.
- **Escape-sequence processing.** Surfacing `\n` as a
  literal newline, `\x41` as `A`, etc. is a string-decoder
  concern. Callers wanting decoded text apply their own
  pass; the scanner gives them the raw inner bytes.
- **`@spec` body grammar.** Elixir's type-spec mini-grammar
  (loosely parallel to the Erlang type syntax) is a real
  grammar but distinct. v0.1 surfaces the body as raw text
  via `Other`; typed parsing is a separate type-grammar
  parser's domain, not this scanner's.
- **Form correlation.** Matching `@doc` / `@spec` attributes
  with their adjacent `def` / `defmacro` form is line-
  number proximity work the caller does. Lifting that
  work here would require coupling to a deeper AST view we
  do not yet have.
- **Recognition of `@callback`, `@macrocallback`, `@opaque`,
  `@type`, `@behaviour`.** Each carries semantics distinct
  from the four doc-bearing names; a focused sibling crate
  (not yet scoped) is the right shape for them, not an
  extension of this scanner's closed set.
- **Erlang `%% @<tag>` EDoc.** That is `erly-edoc`'s
  domain. The two crates are siblings, not a unified
  doc-attribute reader.
- **OTP 27+ Erlang `-doc(...)` attribute forms.** A
  separate sibling crate (not yet scoped) is the right
  shape for unified Erlang doc reading; the attribute
  syntax and compile-time semantics are distinct from
  Elixir module attributes.
- **Salsa, async, logging.** Sans-io per ADR 0002.

### Deferred (speculative ergonomics)

- **`parse_bytes(&[u8])` entry point.** The `&str` entry
  point is complete; a bytes-accepting variant with
  `ExdocError::NotUtf8` is a convenience layer with no
  domain-completeness basis. Waits for a caller per
  `simplicity.md` (zero-user abstraction is worse than no
  abstraction).

## Definition of done for v0.1

- `DocAttributes`, `DocAttribute`, `AttributeName`,
  `AttributeBody` types with the documented fields.
- `extract_docs(&str) -> DocAttributes` entry point
  implemented; total over its input.
- `AttributeName::as_str` returns the canonical lowercase
  name for each variant.
- Unit tests cover:
  - empty source -> empty `attributes`
  - source with no module attributes -> empty
  - source with attributes but none of the four recognised
    names (e.g. only `@behaviour Foo`) -> empty
  - single-line `@doc "text"` -> one record, `String("text")`
  - heredoc `@moduledoc """\nbody\n"""` -> body with
    heredoc indentation stripped
  - `@doc false` -> `Hidden`
  - `@doc since: "1.0"` -> `Other("since: \"1.0\"")` or
    similar -- assert it's an `Other` with the keyword text
  - `@spec foo(integer()) :: integer()` -> `Other` with the
    `::` signature text
  - charlist `@typedoc 'classic'` -> `String("classic")` (constructed-
    input test; charlist-bodied doc attributes are syntactically
    reachable but compiler-rejected under the pinned Elixir toolchain
    (see Behavioural guarantee 2))
  - multiple attributes on consecutive lines -> records in
    source order
  - nested `defmodule` -> all attributes surfaced
  - attribute outside any `defmodule` -> surfaced (not
    silently dropped)
  - source with a syntax error in unrelated code -> still
    surfaces the recoverable attributes
  - non-ASCII content in string body preserved
- Real-fixture tests against committed `.ex` files under
  `crates/erly-exdoc/tests/fixtures/`:
  - hand-rolled `comprehensive_exdoc.ex`: a module exercising
    all four attribute names + Hidden + Other variants +
    nested modules + heredoc + sigil-falls-through + non-ASCII.
    All doc attributes compile under the pinned Elixir toolchain.
    Maintain manually.
  - hand-rolled `simple_exdoc.ex` exercising the minimum
    happy-path shape.
  Both fixtures are committed and maintained manually;
  `cargo xtask gen-exdoc-fixtures` reports this and exits
  cleanly (no ~/github/ deps needed).
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`.
- `probe(source: &str) -> bool` per ADR 0018, returning true
  when the source contains at least one recognised
  `@doc | @moduledoc | @typedoc | @spec` attribute call.
- All five workspace gates green.
- Scope-doc Status set to `ready`; per-crate at-a-glance
  row in `02-roadmap.md` updated.

## Trust model

Per format-crate tier. Inputs are user-supplied source text
from the user's own toolchain. No DoS hardening. Tree-sitter
recovers from syntax errors; the scanner trusts that recovery.

## Performance budget

- **Workload.** Per-source-file. Typical sizes range from
  <100 lines (a small module) to several thousand lines
  (a generated module or large feature module).
- **Budget.** `probe` first performs a zero-allocation byte scan;
  files without both `@` and a recognised name skip parsing.
  Candidate files build only a tree-sitter tree and stop walking
  at the first match, without constructing the `erly-source`
  green tree, diagnostics, or kind-string table. Full extraction
  remains dominated by `erly-source` parsing, which is ~1ms for
  a ~1000-line Elixir file. Both walks are linear in visited
  named AST nodes. String delimiters are stripped as borrowed
  source slices, so heredoc normalization allocates only its
  final body.
- **Benchmarks.** Deferred per ADR 0015. Trigger is a
  workload that scans hundreds of source files per second.

## Test strategy

- **Unit tests** (`tests/recognition.rs`, `tests/bodies.rs`,
  `tests/positions.rs`): per the DoD bullet list.
- **Real fixtures** (`tests/realfixture.rs`): two committed
  `.ex` files; assert attribute count + name distribution +
  spot-check known-body presence + assert no recognition
  failures.
- **No differential oracle.** Running the Elixir compiler's
  own `Module.get_attribute/2` traversal would conflate scanning
  with compile-time evaluation -- the compiler can rewrite `@doc`
  via `Module.put_attribute/3` and we surface only what is in
  source. Per-shape unit tests + real-fixture spot checks are
  sufficient.

## Runtime stance

`Send + Sync + 'static`; sans-io per ADR 0002. Public surface
depends on `erly-source` (for `Language::Elixir` and
`ByteRange`) and `erly-symbols` (for the canonical attribute-
name strings if the shape grows in a future revision).

## Open questions

1. **Sibling for the OTP 27+ `-doc` Erlang attribute.**
   A focused crate over Erlang `-doc(...)` /
   `-moduledoc(...)` attributes is the obvious next step
   for unified Erlang doc reading. Not yet scoped; the
   syntax and compile-time semantics are distinct from
   Elixir module attributes.
2. **Form correlation helper.** A future
   `correlate(attributes: &DocAttributes, module: &ElixirModule)
   -> HashMap<FunRef, &DocAttribute>` would do the line-proximity
   matching callers currently DIY. v0.1 leaves it to callers;
   the helper is speculative ergonomics (the raw line-number
   data is complete) and waits for a second caller to justify
   its shape. Also depends on an `ElixirModule` AST view erly
   does not yet have.
3. **Recognise the broader attribute-call set.** `@callback`,
   `@macrocallback`, `@opaque`, `@type`, `@behaviour`, and the
   long tail of compile-time attributes (`@derive`, `@enforce_keys`,
   `@deprecated`, ...) are all `unary_operator(@) > call(...)`
   shapes. Lifting recognition into a focused sibling crate
   is a natural next step; the doc-bearing four were singled
   out for v0.1 because the caller profile is sharper.

## Notes on design choices

- **One entry point, source-string input.** Mirrors `erly-edoc`.
  Callers wanting to reuse a parsed tree can call
  `erly_source::parse(Language::Elixir, source)` themselves and
  walk for the attribute pattern; v0.1 prioritises the ergonomic
  `&str -> DocAttributes` shape.
- **`AttributeName` as closed enum.** The four recognised
  names are explicitly chosen for v0.1; an `Unknown(String)`
  variant would be wrong because the scanner does not surface
  unrecognised attributes at all (closed-set scope).
- **`AttributeBody` with three variants.** `String` for the
  90%-case literal body; `Hidden` for the semantically
  load-bearing `false` shape; `Other` as the honest catch-all
  for keyword lists / signatures / sigils / complex
  expressions. Surfacing `Spec`-typed signatures as a variant
  was considered and rejected: the typed grammar parser does
  not exist yet, and `Other` carrying the raw text is what
  callers can act on today.
- **`probe()` per ADR 0018.** Matches the file-reading-crate
  convention even though the input is UTF-8 source rather
  than a binary format; a tool builder iterating over a mixed
  source tree wants the same shape across `erly-edoc`,
  `erly-exdoc`, and future doc-format crates.
- **No form correlation in scope.** Form correlation requires
  a `Module`-shaped AST view we do not have for Elixir today.
  Lifting it here would couple the scanner to a not-yet-shipped
  Elixir AST crate; the line-number proximity walk is two
  lines of code in the caller and gives them freedom to
  decide what counts as "adjacent."
