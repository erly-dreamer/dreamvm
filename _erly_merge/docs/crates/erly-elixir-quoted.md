# erly-elixir-quoted

Status: ready
Release: v0.1
Layer: 3 (uses `erly-source`)

## What this crate is

A structural scanner for Elixir source files. Parses Elixir
source via `erly-source` (tree-sitter-elixir) and walks the
resulting tree to surface module definitions, function /
macro / guard definitions, and the use/import/alias/require
calls inside each module. Output is a flat, typed
`ElixirSource` value carrying byte-range spans and source-line
positions for every recognised structural element.

The crate is a *structural scanner*, not a *typed AST decoder*.
It deliberately does NOT:

- Type the expression tree inside function bodies. Expressions
  surface only via their `body_span` byte range; callers that
  want deep-typed expressions walk the tree from `erly-source`
  directly or wait on a future `erly-elixir-expr` sibling crate.
- Re-decode module-attribute calls (`@doc`, `@moduledoc`,
  `@spec`, `@typedoc`). That domain belongs to `erly-exdoc`.
- Resolve `use` / `import` / `alias` references to their
  target modules. The calls are surfaced verbatim; resolution
  is a separate analysis pass.
- Handle macro expansion. The output reflects what is in the
  source text; macro-expanded forms appear only when the
  source contains the expanded shape literally. Post-expansion
  AST is `erly-elixir-dbgi`'s domain.
- Correlate functions with their `@doc` / `@spec` siblings.
  Callers that need this combine an attribute scanner's output
  with this crate's `start_line`.
- Process escape sequences inside string / charlist / sigil
  literals. Spans point at source bytes; callers extract
  what they need.

This split keeps the scanner focused: tool builders writing
formatters, refactoring tools, macro inspectors, LSP-style
analyses, and doc-completeness linters get structural anchors
without the crate taking a position on every expression shape.

The crate is the source-text twin of `erly-elixir-dbgi`:
both surface "what's in this Elixir module," but at different
fidelity tiers and from different inputs. `erly-elixir-quoted`
sees comments, formatting, sigils, syntactic sugar -- everything
present in the source. `erly-elixir-dbgi` sees the compiler's
post-macro-expansion view with resolved names and line metadata.
A tool builder picks the tier they need; callers wanting both
can compose.

Caller note (corrected post-build): an earlier draft of this
doc named the Elixir *branch* reverse-mapping in
`erly-cover-blocking` as the concrete caller, on the assumption
that mapping an instrumented branch back to an Elixir source
position needed this source-text view joined with the compiled
view. That turned out to be wrong: the reverse-mapping (tier-A:
source `file`/`line`/arm-index) needs *neither* this crate nor
`erly-elixir-dbgi`. Elixir embeds `.ex` source lines in its
debug info and they survive the
`elixir_erl:debug_info(erlang_v1, ...)` conversion, so
erly-cover-blocking's form-patch path already has the source lines it
needs (verified via probe + realotp). This crate is justified on
toolbox-completeness grounds, not a single named caller:
structural anchors for formatters, refactoring tools, macro
inspectors, LSP-style analyses, and doc-completeness linters. A
semantic source-construct mapping (naming which `cond`/`with`
an expanded branch came from) is the only thing that would
consume this crate's spans; that is a separate analysis concern
(many-to-many under macro expansion), not scanner work.

References:

- `tree-sitter-elixir` grammar (workspace-pinned). The
  canonical AST shapes for module-level forms are:
  `call(identifier=defmodule, ...)` for module definitions;
  `call(identifier=def | defp | defmacro | defmacrop |
  defguard | defguardp, ...)` for function-flavored forms;
  `call(identifier=use | import | alias | require, ...)` for
  the four module-relationship forms.
- `~/github/elixir-lang/elixir/lib/elixir/lib/code.ex` --
  `Code.string_to_quoted/2` is the Elixir-side reference for
  quoted-AST shape. We do NOT call into it; tree-sitter's
  grammar is our source.
- `~/github/elixir-lang/elixir/lib/elixir/lib/module.ex` --
  canonical descriptions of `defmodule`, attribute behaviours,
  function-definition kinds.

## Scope

### Crate-wide shape

```text
// One entry point. Input is UTF-8 Elixir source; output is the
// typed structural projection. Total over its input.
pub fn extract(source: &str) -> ElixirSource;

pub fn probe(source: &str) -> bool;  // ADR 0018

pub struct ElixirSource {
    /// Module definitions in source order, top-level and nested.
    pub modules: Vec<ModuleDef>,
    /// Top-level forms outside any defmodule (Elixir scripts
    /// and .exs files often have these).
    pub top_level: Vec<TopLevelForm>,
}

pub struct ModuleDef {
    /// Dotted module path as written in source. `defmodule A.B.C`
    /// produces `parts: ["A", "B", "C"]`. Nested `defmodule X`
    /// inside `defmodule A do ... end` produces `parts: ["X"]`
    /// (NOT the resolved fully-qualified form -- callers compose
    /// nested-module names themselves; the compiler's
    /// `Elixir.A.B.C.X` atom shape lives in erly-elixir-dbgi).
    pub name: ModuleName,
    /// Byte range of the full `defmodule ... end` block.
    pub span: ByteRange,
    /// Byte range of the `do ... end` body interior, exclusive
    /// of the `do` and `end` keywords.
    pub body_span: ByteRange,
    /// Line of `defmodule` (1-based).
    pub start_line: u32,
    /// Line of the matching `end` (1-based).
    pub end_line: u32,
    /// Function-flavored definitions inside this module's body.
    pub functions: Vec<FunctionDef>,
    /// `use Foo, opts` calls inside the module body.
    pub use_calls: Vec<UseCall>,
    /// `import Foo` / `import Foo, only: [...]` calls.
    pub import_calls: Vec<ImportCall>,
    /// `alias Foo.Bar` / `alias Foo.{Bar, Baz}` calls.
    pub alias_calls: Vec<AliasCall>,
    /// `require Foo` calls.
    pub require_calls: Vec<RequireCall>,
    /// Nested `defmodule` definitions inside this module's body.
    pub nested: Vec<ModuleDef>,
}

pub struct ModuleName {
    /// Dotted path as written. Note: Elixir source allows
    /// macro-expression module names (`apply(M, :f, [])` etc.);
    /// only literal dotted-path names are surfaced. Calls whose
    /// module name is a runtime expression are NOT recognised
    /// as `defmodule`.
    pub parts: Vec<String>,
}

pub struct FunctionDef {
    pub name: String,
    /// Arity counted from the literal `args` list. Default
    /// arguments (`x \\ 0`) count as one parameter; the arity
    /// is the syntactic arity, not the compiler-expanded
    /// per-default-arity set.
    pub arity: u32,
    pub kind: FunctionKind,
    pub visibility: Visibility,
    /// Byte range of the full `def name(...) do ... end` form.
    pub span: ByteRange,
    /// Byte range of the function head (name + args + guard),
    /// exclusive of the body.
    pub head_span: ByteRange,
    /// Byte range of the body interior, or None for forms
    /// where the body is a `do:` short-form keyword (in which
    /// case the body is one expression captured in `span`).
    pub body_span: Option<ByteRange>,
    pub start_line: u32,
    pub end_line: u32,
}

pub enum FunctionKind {
    Def,
    Defmacro,
    Defguard,
}

pub enum Visibility {
    Public,   // def / defmacro / defguard
    Private,  // defp / defmacrop / defguardp
}

pub struct UseCall {
    /// Module name as written in `use Foo` (dotted path).
    pub module: ModuleName,
    /// Byte range of the full `use ...` call.
    pub span: ByteRange,
    pub line: u32,
}

pub struct ImportCall {
    pub module: ModuleName,
    pub span: ByteRange,
    pub line: u32,
}

pub struct AliasCall {
    /// For `alias Foo.{Bar, Baz}` this records one entry per
    /// expanded path (`Foo.Bar`, `Foo.Baz`).
    pub module: ModuleName,
    /// Optional `:as` rename, e.g. `alias Foo, as: F` ->
    /// `Some(["F"])`. The default name (last segment) is NOT
    /// materialised; callers default to `module.parts.last()`
    /// when `as` is None.
    pub as_alias: Option<ModuleName>,
    pub span: ByteRange,
    pub line: u32,
}

pub struct RequireCall {
    pub module: ModuleName,
    pub as_alias: Option<ModuleName>,
    pub span: ByteRange,
    pub line: u32,
}

pub enum TopLevelForm {
    /// Top-level expression (not a defmodule). Span anchors the
    /// expression; kind_string carries the tree-sitter node kind
    /// for callers that want to dispatch on it.
    Expression {
        span: ByteRange,
        start_line: u32,
        end_line: u32,
        kind_string: String,
    },
}
```

`ByteRange` is `erly_source::ByteRange`, re-exported at this crate's
root (`pub use erly_source::ByteRange;`) so a caller reading a span
needs no direct `erly-source` dependency to name it.

### Error type

`extract` and `probe` take `&str`, which is already valid UTF-8.
Both are total: they return their values directly with no
`Result` wrapper. If the source has parse errors (tree-sitter
recovers via `ERROR` / `MISSING` nodes), the scanner returns
whatever recognisable structural elements it could lift and
silently skips the malformed regions. Callers wanting parse-
error diagnostics use `erly_source::parse(Language::Elixir,
source).errors` directly.

No public error type at v0.1.

### Behavioural guarantees

1. **Closed-set form recognition.** Only the named module-
   relationship calls (`use`, `import`, `alias`, `require`),
   the six function-flavored definition kinds, and `defmodule`
   produce records. Arbitrary `@<attr>` calls do NOT (delegated
   to `erly-exdoc`); arbitrary user-defined calls do NOT.
2. **Literal-name dotted modules only.** `defmodule A.B.C`
   surfaces; `defmodule mod_name`, `defmodule apply(M, :get,
   [])`, or any other non-literal-dotted-path name is silently
   skipped. Same rule for `use` / `import` / `alias` /
   `require` arguments.
3. **Nesting preserved, not flattened.** Inner `defmodule X`
   inside `defmodule A` produces `A.nested = [X]` with
   `X.name.parts = ["X"]`. Callers that want fully-qualified
   names (`A.X`) compose them by walking the tree. (The
   compiler-mangled `Elixir.A.X` atom shape is erly-elixir-
   dbgi's domain.)
4. **`do:` short-form recognition.** `def f(x), do: x + 1`
   produces a `FunctionDef` with `body_span = None` (the body
   is captured within `span`). `def f(x) do ... end` produces
   `body_span = Some(...)`.
5. **Default-argument arity is syntactic.** `def f(a, b \\ 0)`
   reports `arity = 2`; the compiler-expanded `f/1` and `f/2`
   shapes belong to erly-elixir-dbgi.
6. **`alias Foo.{Bar, Baz}` expands to multi-entry.** One
   `AliasCall` per resolved path; each entry carries its own
   span (the slice covering the corresponding identifier).
7. **`ERROR` / `MISSING` resilience.** Tree-sitter's error
   recovery is trusted; partial source produces records for
   recognisable forms with the recovered spans.

## Out of scope

### Out of domain

- **Expression-tree typing.** v0.1 surfaces function bodies
  only as byte ranges. A full Elixir expression AST is a
  different kind of crate, not scanner work; a future
  `erly-elixir-expr` sibling (layer 3) is the natural home.
  Prior-art expression typers run ~2.4k LOC, confirming the
  scope separation.
- **Macro expansion.** Pre-expansion is what this crate sees.
  Post-expansion is erly-elixir-dbgi's domain.
- **Module attribute decoding.** erly-exdoc owns this.
- **Type signatures.** `@spec` / `@type` / `@callback`
  bodies are not parsed; erly-exdoc surfaces them as raw
  source text. A typespec-grammar parser is a separate
  parser domain.
- **Cross-module resolution.** `alias`, `import`, `use` are
  surfaced verbatim; resolving them to target modules is a
  separate analysis crate's job.
- **Comment extraction.** Comments live in `erly-source`'s
  syntax tree; callers walk the rowan tree themselves.
- **Function-default-argument expansion.** `def f(a, b \\ 0)`
  syntactically reports `arity = 2`. The compiler emits an
  `f/1` and `f/2` pair; that expanded view belongs in
  erly-elixir-dbgi, which reads the compiled BEAM.
- **OTP `-doc(...)` attribute equivalents** (Erlang OTP 27+
  `-doc` attributes): wrong language. erly-edoc + a future
  `erly-doc-attribute` cover Erlang.
- **Salsa, async, logging.** Sans-io per ADR 0002.

### Deferred (with engineering reason)

- **Macro-call argument decoding (speculative ergonomics).**
  `use Foo, opts` carries an arbitrary `opts` keyword list.
  v0.1 surfaces only the module path; the `opts` byte range
  is in `span`. Typed opts decoding is sugar on an
  already-complete surface (the span is there; callers walk
  the tree).
- **`parse_bytes(&[u8])` entry point (speculative
  ergonomics).** Matches the format-crate pattern; no caller
  reads raw file bytes through this crate today.

## Definition of done for v0.1

- `ElixirSource`, `ModuleDef`, `FunctionDef`, `UseCall`,
  `ImportCall`, `AliasCall`, `RequireCall`, `ModuleName`,
  `FunctionKind`, `Visibility`, `TopLevelForm` types with the
  documented fields.
- `extract(&str) -> ElixirSource` and `probe(&str) -> bool`
  entry points, both total over their input.
- Unit tests cover:
  - empty source -> empty `modules` and `top_level`
  - single `defmodule A do end` -> one `ModuleDef`, empty
    fields
  - `defmodule A.B.C` -> `name.parts == ["A", "B", "C"]`
  - nested `defmodule` -> `nested` populated, parent surfaces
  - `def`, `defp`, `defmacro`, `defmacrop`, `defguard`,
    `defguardp` -> each with correct `kind` / `visibility`
  - `do:` short-form vs `do ... end` long-form -> body_span
    is `None` vs `Some(...)`
  - default arguments counted in arity
  - `use Foo`, `import Foo`, `alias Foo.{Bar, Baz}` (multi-
    entry), `require Foo` -> records with correct spans
  - non-literal-dotted-path arguments (e.g. `alias var.Mod`)
    silently skipped
  - top-level expression in `.exs` script -> `top_level`
    populated with kind_string
  - syntax error in unrelated form -> recovered records
    still produced
- Real-fixture tests under `tests/fixtures/`:
  - hand-rolled `comprehensive_elixir_quoted.ex`: a module
    exercising every recognised form (all six function kinds,
    all four module-relationship calls, nested modules, both
    body shapes, default args). Maintain manually.
  - hand-rolled `simple_elixir_quoted.ex`: minimal happy path.
  - hand-rolled `short_form_module.ex`: exercises
    `defmodule Foo, do: body` one-liner (short-form) modules
    with `use`, function, and alias declarations. Exercises
    the `body_span: None` path for short-form `do:` syntax vs
    the `Some(...)` path for `do ... end` long-form.
  All three fixtures must compile under the `mise.toml`-pinned
  toolchain (`check-fixtures-compile` gate covers this).
- Layer 3 entry in `crates/xtask/src/main.rs::layer_map`.
- `probe()` per ADR 0018.
- All five workspace gates green; `check-fixtures-compile`
  green.
- Scope-doc Status set to `ready`; per-crate at-a-glance
  row in `02-roadmap.md` updated.

## Trust model

Per format-crate tier. Inputs are user-supplied source text
from the user's own toolchain. No DoS hardening. Tree-sitter
recovers from syntax errors; the scanner trusts that recovery.

## Performance budget

- **Workload.** Per-source-file. Typical Elixir files are
  <500 lines; the long tail (generated modules, Phoenix
  views) can reach several thousand.
- **Budget.** Extraction is dominated by `erly-source`'s
  tree-sitter parse; its walk is linear in the number of
  module/function/relationship calls. `probe` rejects files
  without a `defmodule` spelling before parsing. Candidates use
  a bare tree-sitter tree without Rowan nodes, diagnostics, or
  kind-string allocation. Brace-expanded module paths reserve
  their complete prefix and suffix capacity before cloning the
  owned path segments required by each result. Import, alias,
  and require extraction append directly to their module
  collectors without allocating temporary per-form vectors.
- **Benchmarks.** Deferred per ADR 0015. Trigger is a
  workload that scans hundreds of source files per second.

## Test strategy

- **Unit tests** (`tests/forms.rs`, `tests/names.rs`,
  `tests/positions.rs`): per the DoD bullet list.
- **Real fixtures** (`tests/realfixture.rs`): three committed
  `.ex` files; assert structural counts + spot-check known
  module/function presence.
- **No differential oracle.** Running Elixir's own
  `Code.string_to_quoted/2` and comparing would conflate
  scanning with macro-expansion-tier semantics (Code.string_
  to_quoted gives the runtime quoted form, which has the
  compiler's normalisation applied; we surface source-fidelity
  shape). Per-shape unit tests + real-fixture spot checks are
  sufficient. (ADR 0008 names the differential discipline for
  format/protocol crates; this crate is a source-text
  scanner, outside that domain. ADR 0010's view-crate
  carve-out does not apply.)

## Runtime stance

`Send + Sync + 'static`; sans-io per ADR 0002. Public surface
depends on `erly-source` for `Language::Elixir`, parse-tree
walking primitives, and `ByteRange`.

## Open questions

1. **Function-clause uniqueness.** A module can have multiple
   `def f(...)` clauses with the same name/arity (Elixir
   pattern matching). v0.1 surfaces each as a separate
   `FunctionDef` (one per source clause). Callers wanting
   the merged "function family" view group by `(name, arity)`
   themselves. The compiler-merged shape lives in
   erly-elixir-dbgi.
2. **`when` guards in function heads.** v0.1 surfaces the
   full `head_span` including the `when ...` clause; no
   separate `guard_span` field. A split is speculative
   ergonomics; callers wanting guard analysis re-parse the
   `head_span` tail.
3. **`defstruct`, `defprotocol`, `defimpl`, `defexception`.**
   These are top-level forms with structural meaning. v0.1
   does NOT surface them as separate types (they appear in
   the module body as function-like calls with non-recognised
   names). Typed variants are a candidate for a future
   revision.

## Notes on design choices

- **Structural scanner, not deep AST.** Mirrors erly-edoc
  and erly-exdoc's scope: surface the structural anchors,
  let callers walk deeper via erly-source's tree. The
  erly-erl-ast pattern (deep typed AST) is appropriate for
  the post-compiler input where the shape is closed; for
  source-text Elixir the open-ended expression surface
  argues for narrower v0.1.
- **No shared identity type with erly-elixir-dbgi.** Source-
  text `ModuleName { parts: Vec<String> }` and Dbgi's
  compiler-mangled `Elixir.A.B.C` atom shape are different
  enough that forcing a shared type creates conversion noise
  more than it eliminates. Callers that need both compose
  the conversion themselves.
- **`String` for `parts`, not `Atom`.** Source-text
  module names are not necessarily registered atoms (the
  source can use as-yet-undefined module names). `String`
  is honest about source-text fidelity.
- **No `alias .{Bar, Baz}` collapsing.** Each expanded path
  gets its own entry so callers iterating aliases see one
  module per record.
- **Nested-module nesting preserved.** Flattening to fully-
  qualified names is a derived view; keeping the source
  structure makes the source-to-name mapping invertible.

## Implementation hints for the buildout dispatcher

These are notes the design pass left behind for whoever
implements the crate. Not a contract; the contract is
everything above. These are pre-emptive answers to questions
that came up during the design and are worth pre-resolving so
a fresh implementer does not have to rediscover them.

- **Structural template.** `crates/erly-exdoc/` is the
  closest sibling -- same layer, same `erly-source`
  dependency, same scanner discipline. Mirror its
  `Cargo.toml`, `src/lib.rs`, `src/scanner.rs`,
  `src/types.rs`, and tests layout. Do NOT cite ADR 0010 in
  scope-doc, `lib.rs`, or `Cargo.toml` comments; use the
  self-contained "no differential oracle because running
  `Code.string_to_quoted/2` would conflate scanning with
  macro-expansion-tier semantics" wording (the test-strategy
  section above already has it).
- **Probe tree-sitter-elixir node shapes yourself.** A
  scratch program parsing representative source via
  `tree_sitter_elixir::LANGUAGE` and printing the tree saved
  the erly-exdoc buildout from several misclassifications.
  Confirm: `defmodule A.B.C` and how the dotted name node is
  structured; nested `defmodule`; `def name(args), do: body`
  vs `def name(args) do ... end` (the body shape differs);
  the six function kinds (`def`, `defp`, `defmacro`,
  `defmacrop`, `defguard`, `defguardp`) as
  `call(identifier=...)` shapes; `def f(a, b \\ 0)` default
  arguments and arity counting; `use Foo`, `import Foo`,
  `alias Foo.{Bar, Baz}` (multi-entry expansion!), `require
  Foo`, `alias Foo, as: F` (the `as:` keyword). Clean up the
  scratch program; do not commit it.
- **Fixture compile verification.** Real fixtures must pass
  `cargo xtask check-fixtures-compile` (now part of `just
  preflight`). Verify each new `.ex` fixture compiles cleanly
  via `mise exec -- elixirc <fixture> -o /tmp/elixir-out`
  before commit. The Elixir 1.x charlist + `true` rejections
  documented in `docs/upstream-footguns.md` apply here too --
  do not use `@doc 'charlist'` or `@doc true` shapes in
  fixtures (they exist for testing constructed-input branches
  but fail at compile time).
- **Single-commit buildout shape.** Skeleton + parser + tests
  + fixtures land in one `feat:` commit per
  `feedback_single_commit_buildout`. Fresh-eyes review fixes
  (if any surface) go in a separate `refactor(elixir-quoted):
  fresh-eyes review fixes` commit. Scope-doc Status flip and
  roadmap row flip go in a third `docs(plan,elixir-quoted):
  flip to ready` commit per the erly-exdoc precedent. Stage
  files explicitly (no `git add -A` / `git commit -a`) per
  `feedback_parallel_subagent_dispatch`.
- **xtask integration.** Add a Layer 3 entry to
  `crates/xtask/src/main.rs::layer_map` alongside the other
  layer-3 crates. Add to the workspace `members` list in the
  top-level `Cargo.toml`. No `gen-elixir-quoted-fixtures`
  xtask needed at v0.1 (fixtures are hand-maintained; mirror
  erly-exdoc).
