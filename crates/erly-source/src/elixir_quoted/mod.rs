//! Extract structural elements from Elixir source: module definitions,
//! function-flavored definitions (`def`/`defp`/`defmacro`/`defmacrop`/
//! `defguard`/`defguardp`), and the four module-relationship calls (`use`,
//! `import`, `alias`, `require`).
//!
//! The output is a typed projection with byte-range spans and source-line
//! positions, giving static analysers, LSP servers, refactoring tools, and
//! documentation linters structured access to source-level shape without
//! re-implementing the tree-sitter walk.
//!
//! This module is compiled only when the crate's `elixir` Cargo feature is
//! enabled (the default build enables `erlang` only).
//!
//! ## Quick start
//!
//! ```
//! use erly_source::elixir_quoted::extract;
//!
//! let src = "defmodule Foo do\n  def hello(), do: :world\nend\n";
//! let result = extract(src);
//! assert_eq!(result.modules.len(), 1);
//! assert_eq!(result.modules[0].name.parts, ["Foo"]);
//! assert_eq!(result.modules[0].functions.len(), 1);
//! assert_eq!(result.modules[0].functions[0].name, "hello");
//! ```
//!
//! ## Background
//!
//! Elixir source organises around `defmodule` blocks. Inside each module,
//! `def`/`defp`/`defmacro`/`defmacrop`/`defguard`/`defguardp` define functions
//! and macros, while `use`, `import`, `alias`, and `require` establish module
//! relationships. This module walks the tree-sitter parse of the source
//! (via `crate::parse`) and lifts those structural forms into typed records.
//!
//! It is a structural scanner, not a typed expression-tree decoder: function
//! bodies surface as byte ranges, not as a typed expression AST. The
//! source-text fidelity (comments, formatting, sigils, and syntactic sugar
//! preserved) makes the output suitable for formatters, refactoring tools,
//! and doc-completeness linters.
//!
//! ## Main entry points
//!
//! - [`extract`]: walk an Elixir source string and return the typed
//!   [`ElixirSource`] projection.
//! - [`probe`]: cheap check for whether the source contains a candidate
//!   `defmodule` call whose first argument is a literal dotted-path (alias)
//!   name. Negative files avoid parsing; candidates skip the full
//!   source-tree allocation. A positive probe is a prefilter, not a
//!   guarantee: [`extract`] additionally requires a recognisable body
//!   (`do` block or `do:` value) before it surfaces a module.
//! - [`ElixirSource`]: the top-level result. Walk its `modules` and
//!   `top_level` fields for module definitions and forms outside any
//!   `defmodule`.
//! - [`ModuleDef`]: a single `defmodule` with its functions, relationship
//!   calls, and nested modules.
//! - [`FunctionDef`]: a function or macro definition with name, arity, kind,
//!   and visibility.
//!
//! ## Related crates
//!
//! - `crate::parse`: the tree-sitter parse this module walks. Callers wanting
//!   the lossless CST, kind strings, or parse diagnostics alongside the
//!   structural records use `erly-source`'s [`crate::ParsedSource`] directly.
//! - this crate's sibling module `crate::exdoc`: decodes Elixir module
//!   attributes (`@doc`, `@moduledoc`, `@typedoc`, `@spec`). This module
//!   skips module attributes.
//! - `erly-syntax`: `elixir_dbgi` reads the BEAM `Dbgi` chunk for the
//!   post-macro-expansion view with resolved names. Use it when you need
//!   the compiler's view rather than the source-text view.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: no sockets, no runtime, no threads, no logging. [`extract`] and
//! [`probe`] are total over their `&str` input within the crate's `u32`
//! byte-span domain (sources of up to `u32::MAX - 1` bytes; larger inputs
//! are rejected up front). Tree-sitter's error recovery
//! surfaces any recognisable forms in malformed source and silently skips
//! unrecognisable regions; callers wanting parse-error diagnostics use
//! `erly-source` directly.
//!
//! The scanner is deliberately narrow. It does not:
//!
//! - Resolve module names to fully-qualified `Elixir.A.B.C` atom forms (that
//!   belongs to `erly-syntax::elixir_dbgi`).
//! - Expand macro calls or evaluate `@attr` values (use this crate's
//!   `exdoc` module for ExDoc attributes).
//! - Produce a compiler-normalised quoted form (that is
//!   `Code.string_to_quoted/2` territory, outside this crate's domain).
//! - Surface `@callback`, `@type`, `@behaviour`, or other module attributes.
//! - Count compiler-expanded default-arity variants (`def f(a, b \\ 0)` is
//!   arity 2 syntactically; the compiler-expanded `f/1` and `f/2` are in
//!   `erly-syntax::elixir_dbgi`).

mod scanner;
mod types;

// `FunctionDef::span` and the other span fields are `ByteRange`s into
// the scanned source, so a caller reading a span can name the type
// directly from `erly_source::elixir_quoted`.
pub use crate::ByteRange;

pub use scanner::{extract, probe};
pub use types::{
    AliasCall, ElixirSource, FunctionDef, FunctionKind, ImportCall, ModuleDef, ModuleName,
    RequireCall, TopLevelForm, UseCall, Visibility,
};
