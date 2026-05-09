//! Tree-sitter-backed source parsing for Erlang, Elixir, and Gleam.
//!
//! # Overview
//!
//! This crate accepts source bytes (UTF-8) for any of the three BEAM-target
//! languages and returns a [`ParsedSource`]: a rowan lossless concrete syntax
//! tree paired with span helpers and a live tree-sitter tree for incremental
//! re-parses.
//!
//! # Entry points
//!
//! ```text
//! let parsed = rizer_source::parse(Language::Erlang, source_text);
//! assert!(parsed.errors.is_empty());
//! ```
//!
//! # Sans-io
//!
//! The crate does no file I/O, no logging, no async. It accepts `&str` and
//! returns a value. File reading and project discovery belong to consumers.

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::panic)]

use std::path::Path;

pub mod cst;
pub mod parse;
pub mod span;

pub use cst::{RowanLanguage, SyntaxKind};
pub use parse::{ParseError, ParseOptions, ParsedSource, parse, parse_with_options};
pub use rowan::{Direction, GreenNode, NodeOrToken, WalkEvent};
pub use span::{ByteRange, LineColumn, LineMap};

/// Type alias for the rowan `SyntaxNode` parameterised over [`RowanLanguage`].
///
/// Consumers walk the CST using this type. The `SyntaxKind` values are opaque;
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
