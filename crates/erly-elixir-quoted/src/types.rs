//! Typed output types for the Elixir structural scanner.

use erly_source::ByteRange;

/// The full structural projection of an Elixir source file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElixirSource {
    /// Module definitions in source order, top-level and nested.
    pub modules: Vec<ModuleDef>,
    /// Top-level forms outside any defmodule (Elixir scripts
    /// and `.exs` files often have these).
    pub top_level: Vec<TopLevelForm>,
}

/// A single `defmodule` definition with all its structural contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleDef {
    /// Dotted module path as written in source. `defmodule A.B.C`
    /// produces `parts: ["A", "B", "C"]`. Nested `defmodule X`
    /// inside `defmodule A do ... end` produces `parts: ["X"]`
    /// (NOT the resolved fully-qualified form -- callers compose
    /// nested-module names themselves).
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

/// A dotted module name as written in source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleName {
    /// Dotted path segments. `A.B.C` -> `["A", "B", "C"]`.
    /// Elixir source allows macro-expression module names; only
    /// literal dotted-path (alias) names are surfaced here.
    pub parts: Vec<String>,
}

/// A function-flavored definition inside a module body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionDef {
    /// The function name.
    pub name: String,
    /// Arity counted from the literal argument list. Default
    /// arguments (`x \\ 0`) count as one parameter; the arity
    /// is the syntactic arity, not the compiler-expanded
    /// per-default-arity set.
    pub arity: u32,
    /// Whether this is a `def`/`defp`, `defmacro`/`defmacrop`,
    /// or `defguard`/`defguardp`.
    pub kind: FunctionKind,
    /// Whether the definition is public or private.
    pub visibility: Visibility,
    /// Byte range of the full definition form.
    pub span: ByteRange,
    /// Byte range of the function head (name + args + guard),
    /// exclusive of the body.
    pub head_span: ByteRange,
    /// Byte range of the body interior, or `None` for forms
    /// where the body is a `do:` short-form keyword (in which
    /// case the body is one expression captured in `span`).
    pub body_span: Option<ByteRange>,
    /// Line of the definition start (1-based).
    pub start_line: u32,
    /// Line of the definition end (1-based).
    pub end_line: u32,
}

/// Classification of a function-flavored definition kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FunctionKind {
    /// `def` or `defp`.
    Def,
    /// `defmacro` or `defmacrop`.
    Defmacro,
    /// `defguard` or `defguardp`.
    Defguard,
}

/// Visibility of a function-flavored definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    /// `def`, `defmacro`, `defguard`.
    Public,
    /// `defp`, `defmacrop`, `defguardp`.
    Private,
}

/// A `use Foo` or `use Foo, opts` call inside a module body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UseCall {
    /// Module name as written in `use Foo` (dotted path).
    pub module: ModuleName,
    /// Byte range of the full `use ...` call.
    pub span: ByteRange,
    /// Line of the call (1-based).
    pub line: u32,
}

/// An `import Foo` or `import Foo, only: [...]` call inside a module body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportCall {
    /// Module name as written in `import Foo.Bar`.
    pub module: ModuleName,
    /// Byte range of the full `import ...` call.
    pub span: ByteRange,
    /// Line of the call (1-based).
    pub line: u32,
}

/// An `alias Foo.Bar` or `alias Foo.{Bar, Baz}` call inside a module body.
///
/// For `alias Foo.{Bar, Baz}` this records one `AliasCall` per expanded path
/// (`Foo.Bar`, `Foo.Baz`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AliasCall {
    /// The resolved module name for this alias entry.
    pub module: ModuleName,
    /// Optional `:as` rename, e.g. `alias Foo, as: F` ->
    /// `Some(["F"])`. The default name (last segment) is NOT
    /// materialised; consumers default to `module.parts.last()`
    /// when `as` is `None`.
    pub as_alias: Option<ModuleName>,
    /// Byte range of the full `alias ...` call (or the specific
    /// identifier within a multi-alias brace expansion).
    pub span: ByteRange,
    /// Line of the alias call (1-based).
    pub line: u32,
}

/// A `require Foo` or `require Foo, as: Bar` call inside a module body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequireCall {
    /// Module name as written in `require Foo`.
    pub module: ModuleName,
    /// Optional `:as` rename, e.g. `require Foo, as: Bar` ->
    /// `Some(["Bar"])`. `require` accepts the same `as:` option as `alias`;
    /// see `elixir_expand.erl:103`. The default name (last segment) is NOT
    /// materialised; consumers default to `module.parts.last()` when `as`
    /// is `None`.
    pub as_alias: Option<ModuleName>,
    /// Byte range of the full `require ...` call (or the specific
    /// identifier within a multi-require brace expansion).
    pub span: ByteRange,
    /// Line of the call (1-based).
    pub line: u32,
}

/// A top-level form outside any `defmodule`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TopLevelForm {
    /// A top-level expression (not a defmodule). Span anchors the
    /// expression; `kind_string` carries the tree-sitter node kind
    /// for consumers that want to dispatch on it.
    Expression {
        /// Byte range of the expression.
        span: ByteRange,
        /// Line of the expression start (1-based).
        start_line: u32,
        /// Line of the expression end (1-based).
        end_line: u32,
        /// The tree-sitter node kind string for this expression.
        kind_string: String,
    },
}
