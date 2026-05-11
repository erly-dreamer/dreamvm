//! Scanner for ExDoc module attributes in Elixir source.
//!
//! Parses Elixir source via `rizer-source` (tree-sitter-elixir) and walks the
//! resulting tree for the four documentation-bearing module attributes --
//! `@doc`, `@moduledoc`, `@typedoc`, `@spec` -- producing a typed list of
//! attribute records with their argument text and source span. The output gives
//! doc-generators, LSP hover providers, and documentation-completeness linters
//! structured access to ExDoc-bearing attributes without re-implementing the
//! tree-sitter walk.
//!
//! # Entry point
//!
//! ```
//! # use rizer_exdoc::{extract_docs, AttributeName, AttributeBody};
//! let src = r#"@doc "Does the thing."\n@spec foo() :: :ok"#;
//! let attrs = extract_docs(src);
//! // Results depend on the source content; both attributes are in source order.
//! assert!(attrs.attributes.len() >= 1);
//! assert_eq!(attrs.attributes[0].name, AttributeName::Doc);
//! if let AttributeBody::String(body) = &attrs.attributes[0].body {
//!     assert_eq!(body, "Does the thing.");
//! }
//! ```
//!
//! # What this crate does NOT do
//!
//! - Parse Markdown bodies (consumer choice; ExDoc bodies are Markdown).
//! - Expand sigils (`~S"..."`, `~s"..."`) or interpolation (`#{...}`) --
//!   the raw inner text is surfaced; sigils fall through to `Other`.
//! - Process escape sequences (`\n`, `\"`, ...) inside string literals.
//! - Re-parse `@spec` type signatures into typed shapes.
//! - Correlate `@doc` / `@spec` attributes with their adjacent `def` form.
//! - Recognise `@callback`, `@type`, `@behaviour`, or other non-doc attributes.
//!
//! Layer 3 per ADR 0001. Sans-io per ADR 0002. Depends on `rizer-source` for
//! `Language::Elixir` and `ByteRange`. No `unsafe`. No oracle per ADR 0010.
//!
//! See `docs/crates/rizer-exdoc.md` for the full scope, performance budget,
//! test strategy, and open questions.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod scanner;
mod types;

pub use scanner::{extract_docs, probe};
pub use types::{AttributeBody, AttributeName, DocAttribute, DocAttributes};
