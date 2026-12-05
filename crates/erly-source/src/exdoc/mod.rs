//! Extract ExDoc module-attribute calls from Elixir source.
//!
//! Parses Elixir source via `erly-source` (tree-sitter-elixir) and walks
//! the resulting tree for the four documentation-bearing module attributes
//! (`@doc`, `@moduledoc`, `@typedoc`, `@spec`), returning a typed list of
//! attribute records with their argument text and source span. Doc
//! generators, LSP hover providers, and documentation-completeness linters
//! can consume the structured output without re-implementing the tree-sitter
//! walk.
//!
//! This module is compiled only when the crate's `exdoc` Cargo feature is
//! enabled; that feature also enables `elixir` (the default build enables
//! `erlang` only).
//!
//! ## Quick start
//!
//! ```
//! use erly_source::exdoc::{extract_docs, AttributeName, AttributeBody};
//! // Two attributes on separate lines: @doc then @spec.
//! let src = "@doc \"Does the thing.\"\n@spec foo() :: :ok";
//! let attrs = extract_docs(src);
//! assert_eq!(attrs.attributes.len(), 2);
//! assert_eq!(attrs.attributes[0].name, AttributeName::Doc);
//! let AttributeBody::String(body) = &attrs.attributes[0].body else {
//!     panic!("expected a String body");
//! };
//! assert_eq!(body, "Does the thing.");
//! ```
//!
//! ## Background
//!
//! ExDoc is the documentation generator used by the Elixir ecosystem; it
//! produces the API references hosted on hexdocs.pm. Documentation is
//! attached to modules, functions, and types through module attributes:
//! `@moduledoc` documents a module, `@doc` documents the function or
//! macro that follows it, `@typedoc` documents a type, and `@spec`
//! declares a function's type signature. These attributes are the source
//! of truth for generated reference docs, editor hover text, and
//! doc-coverage checks.
//!
//! This module reads those attributes straight from source text via
//! tree-sitter-elixir. It surfaces what is literally written, without
//! running the Elixir compiler: a `@doc` set dynamically through
//! `Module.put_attribute/3` at compile time is not visible here, only the
//! `@doc ...` forms present in the file.
//!
//! ## Main entry points
//!
//! - [`extract_docs`] - parse Elixir source and return every recognised
//!   attribute call, in source order.
//! - [`probe`] - cheap check for whether the source contains at least one
//!   recognised attribute, without allocating the full result.
//! - [`DocAttributes`] / [`DocAttribute`] - the result collection and one
//!   record per attribute call, carrying name, body, and source span.
//! - [`AttributeName`] - the closed set `doc`, `moduledoc`, `typedoc`,
//!   `spec`.
//! - [`AttributeBody`] - the argument shape: [`AttributeBody::String`] for
//!   string, charlist, and heredoc literals; [`AttributeBody::Hidden`] for
//!   `@doc false`; and [`AttributeBody::Other`] for everything else
//!   (keyword lists, `@spec` signatures, sigils, complex expressions).
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: no sockets, no runtime, no threads. The input is a `&str` and
//! the output is owned typed data, built on `crate::parse(Language::Elixir, ...)`
//! and carrying [`ByteRange`] spans into the scanned source.
//!
//! What this module does not do:
//!
//! - Parse Markdown bodies. ExDoc bodies are Markdown; rendering or
//!   validating them is a caller concern.
//! - Expand sigils (`~S"..."`, `~s"..."`) or interpolation (`#{...}`).
//!   Sigil arguments fall through to [`AttributeBody::Other`].
//! - Process escape sequences (`\n`, `\"`, ...) or interpolation (`#{...}`)
//!   inside string literals; their raw spelling is surfaced verbatim. Heredoc
//!   bodies are additionally normalized per Elixir's rule: the opening header
//!   after `"""` is removed and the closing delimiter's indentation is
//!   stripped from each line.
//! - Re-parse `@spec` type signatures into typed shapes. The signature is
//!   returned as a raw source slice via [`AttributeBody::Other`].
//! - Correlate `@doc` or `@spec` with the adjacent `def` form.
//! - Recognise `@callback`, `@type`, `@behaviour`, or other non-doc
//!   attributes.

mod scanner;
mod types;

// `DocAttribute::span` and the sibling span fields are `ByteRange`s into
// the scanned source, so a caller reading a span can name the type
// directly from `erly_source::exdoc`.
pub use crate::ByteRange;

pub use scanner::{extract_docs, probe};
pub use types::{AttributeBody, AttributeName, DocAttribute, DocAttributes};
