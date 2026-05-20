//! Scanner for Elixir quoted-form structural elements.
//!
//! Parses Elixir source via `rizer-source` (tree-sitter-elixir) and walks the
//! resulting tree to produce a typed structural projection of the source: module
//! definitions (including nested modules), function-flavored definitions, and the
//! four module-relationship calls (`use`, `import`, `alias`, `require`). The
//! output gives static analysers, LSP servers, deployment tooling, and
//! documentation tools structured access to source-level shape without
//! re-implementing the tree-sitter walk.
//!
//! # Entry points
//!
//! ```
//! # use rizer_elixir_quoted::{extract, ElixirSource};
//! let src = "defmodule Foo do\n  def hello(), do: :world\nend\n";
//! let result = extract(src);
//! assert_eq!(result.modules.len(), 1);
//! assert_eq!(result.modules[0].name.parts, ["Foo"]);
//! assert_eq!(result.modules[0].functions.len(), 1);
//! assert_eq!(result.modules[0].functions[0].name, "hello");
//! ```
//!
//! # What this crate does NOT do
//!
//! - Resolve module names to fully-qualified `Elixir.A.B.C` atom forms (that
//!   belongs to `rizer-elixir-dbgi`).
//! - Expand macro calls or evaluate `@attr` values (use `rizer-exdoc` for
//!   ExDoc attributes).
//! - Produce a compiler-normalised quoted form (that is `Code.string_to_quoted/2`
//!   territory, outside this crate's domain).
//! - Surface `@callback`, `@type`, `@behaviour`, or other module attributes.
//! - Count compiler-expanded default-arity variants (`def f(a, b \\ 0)` is arity
//!   2 syntactically; the compiler-expanded `f/1` and `f/2` are in
//!   `rizer-elixir-dbgi`).
//!
//! Layer 3 per ADR 0001. Sans-io per ADR 0002. Depends on `rizer-source` for
//! `Language::Elixir` and `ByteRange`. No `unsafe`. No differential oracle:
//! running `Code.string_to_quoted/2` would conflate scanning with
//! macro-expansion-tier semantics. Per-shape unit tests + real-fixture spot
//! checks are sufficient.
//!
//! See `docs/crates/rizer-elixir-quoted.md` for the full scope, performance
//! budget, test strategy, and open questions.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod scanner;
mod types;

pub use scanner::{extract, probe};
pub use types::{
    AliasCall, ElixirSource, FunctionDef, FunctionKind, ImportCall, ModuleDef, ModuleName,
    RequireCall, TopLevelForm, UseCall, Visibility,
};
