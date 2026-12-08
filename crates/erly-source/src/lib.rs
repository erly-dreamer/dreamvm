//! Inspect Erlang, Elixir, and Gleam source from Rust while preserving the
//! author's comments and spacing. The parser builds a concrete syntax tree,
//! which keeps punctuation and whitespace alongside the declarations. An editor
//! can walk that tree even while the user is halfway through a function.
//!
//! # Quick start
//!
//! ```toml
//! [dependencies]
//! erly-source = "0.1"
//! ```
//!
//! You'll need a C toolchain on the build machine. Tree-sitter and its
//! grammars compile C code, including the default Erlang grammar. All 15
//! `erly-*` crates forbid unsafe code in their own Rust source, and the
//! other 14 build as pure Rust with their default features.
//!
//! ```rust
//! # #[cfg(feature = "erlang")] {
//! use erly_source::{Language, SyntaxNode, parse};
//!
//! let source = "-module(counter).\n\n% Initial value\nnew() -> 0.\n";
//! let parsed = parse(Language::Erlang, source);
//! assert!(parsed.errors.is_empty());
//!
//! let root = SyntaxNode::new_root(parsed.green);
//! assert_eq!(root.text().to_string(), source);
//! # }
//! ```
//!
//! The text recovered from the tree includes the comment and the blank line
//! above it. If an edit leaves a function incomplete, [`ParsedSource::errors`]
//! gives the byte ranges where the parser had to recover.
//!
//! # Working with source
//!
//! - [`Language::from_path`] identifies the language by filename extension.
//!   Enable the matching grammar before calling [`parse()`]. Parsing requires
//!   the source length to fit in a 32-bit byte offset.
//! - [`SyntaxNode`] and [`SyntaxToken`] walk the tree. For a grammar's original
//!   node names, use [`ParsedSource::kind_strings`]. [`LineMap`] turns byte
//!   offsets into lines and columns for diagnostics.
//! - To reparse after an edit, apply the edit to the previous tree-sitter tree
//!   and pass it to [`parse_with_options`].
//!
//! # Feature flags
//!
//! - `erlang` (default), `elixir`, and `gleam` enable their respective grammars.
//!   `elixir` also provides scanners for module definitions and function declarations.
//! - `exdoc` enables `elixir` and extracts Elixir documentation attributes.

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::panic)]
#![allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::path::Path;

pub mod cst;
#[cfg(feature = "elixir")]
pub mod elixir_quoted;
#[cfg(feature = "exdoc")]
pub mod exdoc;
pub mod parse;
pub mod span;

pub use cst::{RowanLanguage, SyntaxKind};
pub use parse::{ParseError, ParseOptions, ParsedSource, parse, parse_with_options};
pub use rowan::{Direction, GreenNode, NodeOrToken, WalkEvent};
pub use span::{ByteRange, LineColumn, LineMap};

/// Type alias for the rowan `SyntaxNode` parameterised over [`RowanLanguage`].
///
/// Callers walk the CST using this type. The `SyntaxKind` values are opaque;
/// use [`ParsedSource::kind_strings`] for grammar-level classification.
pub type SyntaxNode = rowan::SyntaxNode<RowanLanguage>;

/// Type alias for a rowan token leaf parameterised over [`RowanLanguage`].
pub type SyntaxToken = rowan::SyntaxToken<RowanLanguage>;

/// Type alias for either a node or a token, parameterised over [`RowanLanguage`].
pub type SyntaxElement = rowan::SyntaxElement<RowanLanguage>;

/// The source language to parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Language {
    /// Erlang. Grammar: `tree-sitter-erlang`.
    Erlang,
    /// Elixir. Grammar: `tree-sitter-elixir`.
    Elixir,
    /// Gleam. Grammar: `tree-sitter-gleam`.
    Gleam,
}

impl Language {
    /// Detect language from a file extension string (without leading dot).
    ///
    /// Recognised extensions:
    /// - `"erl"`, `"hrl"`, `"escript"` -> [`Language::Erlang`]
    /// - `"ex"`, `"exs"` -> [`Language::Elixir`]
    /// - `"gleam"` -> [`Language::Gleam`]
    ///
    /// Returns `None` for unrecognised extensions.
    ///
    /// Detection is purely syntactic and independent of the enabled grammar
    /// features: a detected language may still be unparseable in a build
    /// compiled without its grammar feature.
    pub fn from_extension(ext: &str) -> Option<Language> {
        match ext {
            "erl" | "hrl" | "escript" => Some(Language::Erlang),
            "ex" | "exs" => Some(Language::Elixir),
            "gleam" => Some(Language::Gleam),
            _ => None,
        }
    }

    /// Detect language from a path by inspecting its extension.
    ///
    /// Convenience wrapper over [`Language::from_extension`]. Returns `None`
    /// if the path has no extension or the extension is unrecognised.
    pub fn from_path(path: &Path) -> Option<Language> {
        let ext = path.extension()?.to_str()?;
        Language::from_extension(ext)
    }
}
