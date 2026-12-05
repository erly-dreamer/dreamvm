//! Parse Erlang, Elixir, and Gleam source into a lossless concrete syntax
//! tree (CST), with byte-offset spans and line/column helpers.
//!
//! Pass UTF-8 source text in, get back a [`ParsedSource`] holding a rowan
//! green tree (the lossless CST rust-analyzer uses), the live tree-sitter
//! tree for incremental re-parses, and any recovery errors tree-sitter
//! reported. Spans remain byte offsets into that text.
//!
//! ## Quick start
//!
//! ```
//! use erly_source::Language;
//!
//! let src = "-module(foo).\n-export([bar/0]).\nbar() -> ok.\n";
//! let parsed = erly_source::parse(Language::Erlang, src);
//! assert!(parsed.errors.is_empty());
//! assert_eq!(parsed.language, Language::Erlang);
//! ```
//!
//! ## Background
//!
//! Tree-sitter is an incremental, error-tolerant parser: broken input still
//! produces a tree, with `ERROR` and `MISSING` nodes marking the recovery
//! sites. This crate surfaces those as [`ParseError`] values rather than
//! failing the call. Rowan is the lossless green-tree representation
//! rust-analyzer uses: every source byte (including whitespace and comments)
//! has a place in the tree, so the original text round-trips exactly.
//!
//! If you are coming from the BEAM side: this crate gives you a typed,
//! walkable view of source text from Rust. The BEAM `Dbgi` debug chunk does
//! not preserve comments or whitespace; the source CST does.
//!
//! ## Main entry points
//!
//! - [`parse()`] / [`parse_with_options()`] - parse a source string into a
//!   [`ParsedSource`]. Both are total: broken input yields a recovery tree
//!   with [`ParseError`] entries, never an `Err`. They panic only on the
//!   documented caller preconditions: a language whose grammar feature is
//!   not compiled in, or a source beyond the crate's `u32` byte-offset
//!   domain.
//! - [`ParsedSource`] - the parse result: the source text, the rowan green
//!   tree, the live tree-sitter tree, the per-node-and-token kind strings,
//!   and the recovered errors.
//! - [`Language`] - selects the grammar, with [`Language::from_path`] and
//!   [`Language::from_extension`] for detection.
//! - [`SyntaxNode`] / [`SyntaxToken`] / [`SyntaxElement`] - typed rowan
//!   cursors for walking the CST.
//! - [`LineMap`] - O(log n) byte-offset to line/column conversion.
//!
//! ## Related crates
//!
//! - `erly-syntax` - sans-I/O BEAM ASTs, specs, behaviours, and structural diff.
//! - `erly-beam` - reads compiled `.beam` bytes when source is unavailable.
//! - `erly-release` - OTP release metadata and Mix/rebar3/Gleam project discovery.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: no file I/O, no runtime, no threads, no logging. The crate
//! accepts `&str` and returns a value; reading files and managing edited
//! buffers belong to the caller.
//!
//! The crate parses source only. It does not type-check, lint, name-resolve,
//! or interpret code. [`SyntaxKind`] is an opaque hash of the tree-sitter
//! kind string (collisions are possible and intentional); use the
//! `kind_strings` field on [`ParsedSource`] for grammar-level classification.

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
