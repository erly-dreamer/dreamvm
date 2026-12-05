//! Core parse function: tree-sitter parse -> [`ParsedSource`] with a rowan green tree.
//!
//! [`parse`] is the primary entry point. It accepts a [`Language`] selector
//! and a UTF-8 source string, drives tree-sitter, builds the rowan green tree,
//! and collects any `ERROR` / `MISSING` nodes as [`ParseError`] values.
//!
//! [`parse_with_options`] accepts a [`ParseOptions`] that lets the caller
//! supply a previous tree-sitter tree for incremental re-parsing. The caller
//! is responsible for calling [`tree_sitter::Tree::edit`] before passing the
//! previous tree.
//!
//! Both functions are **total** -- they always return a [`ParsedSource`] and
//! never return `Err`. Tree-sitter always produces a tree (inserting `ERROR`
//! nodes for unrecognised input). The documented panics are precondition
//! surfaces, not parse outcomes: a source whose language's grammar feature
//! is not compiled in, or a source beyond the crate's `u32` byte-offset
//! domain, is a caller contract violation.

use std::sync::Arc;

use crate::{Language, cst::build_green_tree, span::ByteRange, span::check_source_len};

/// The result of parsing a single source file.
///
/// Returned by [`parse`] and [`parse_with_options`]. The `tree` field carries
/// the live tree-sitter tree so callers can perform incremental re-parses via
/// [`tree_sitter::Tree::edit`] + [`parse_with_options`].
///
/// Callers wanting a hashable/comparable parse result (e.g. for memoisation)
/// should compare on `green` and `kind_strings`, since `tree_sitter::Tree` is
/// `!PartialEq`.
pub struct ParsedSource {
    /// The source language selected for parsing.
    pub language: Language,
    /// The original source text. `Arc<str>` so callers can hold references
    /// without copying.
    pub source: Arc<str>,
    /// The live tree-sitter tree. Kept so callers can do incremental
    /// re-parses (`tree_sitter::Tree::edit` plus [`parse_with_options`]).
    pub tree: tree_sitter::Tree,
    /// Rowan green-tree mirror of the tree-sitter parse. Walk via
    /// `rowan::SyntaxNode::new_root(parsed.green.clone())`.
    pub green: rowan::GreenNode,
    /// Tree-sitter `kind` strings in pre-order traversal order, parallel to
    /// the green tree's nodes and tokens. Callers that want grammar-level
    /// classification beyond [`crate::SyntaxKind`]'s opaque hash can match on
    /// these strings. Tree-sitter owns these names as static grammar data, so
    /// the vector stores them directly without allocating one string per node.
    ///
    /// Synthetic `"$gap"` entries appear for source bytes not assigned to any
    /// tree-sitter node (whitespace, comments outside named nodes). Filter
    /// these if you want only grammar node kinds.
    pub kind_strings: Vec<&'static str>,
    /// Parse errors recovered from `ERROR` and `MISSING` nodes in the
    /// selected grammar's parse. Empty when the grammar reported no recovery
    /// sites for this input.
    pub errors: Vec<ParseError>,
}

/// A single parse error, corresponding to a tree-sitter `ERROR` or `MISSING`
/// recovery node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    /// Byte range of the error in the source.
    pub span: ByteRange,
    /// Short human-readable description. Not a stable API surface; callers
    /// must not parse this string.
    pub message: String,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} at bytes {}..{}",
            self.message, self.span.start, self.span.end
        )
    }
}

impl std::error::Error for ParseError {}

/// Options for [`parse_with_options`].
#[derive(Default)]
pub struct ParseOptions {
    /// Optional previous tree to build on for incremental re-parse.
    ///
    /// The caller is responsible for calling [`tree_sitter::Tree::edit`]
    /// before passing the tree here. Passing a previous tree that has not
    /// been edited to reflect the new source produces incorrect results; the
    /// crate cannot detect this at runtime.
    ///
    /// A previous tree produced by a different grammar is ignored: the call
    /// parses from scratch instead of offering it for reuse, because
    /// tree-sitter's incremental path assumes the old tree shares the
    /// parser's language.
    pub previous_tree: Option<tree_sitter::Tree>,
}

/// Parse `source` as the given `language` and return a [`ParsedSource`].
///
/// This is a shorthand for `parse_with_options(language, source, &ParseOptions::default())`.
///
/// # Panics
///
/// Panics if `erly-source` was compiled without the Cargo feature for
/// `language` (`erlang`, `elixir`, or `gleam`), or if `source` exceeds the
/// crate's `u32` byte-offset domain (see [`crate::LineMap`] and
/// [`ByteRange`]). Both are caller contract violations, not parse outcomes;
/// parse itself never fails.
pub fn parse(language: Language, source: &str) -> ParsedSource {
    parse_with_options(language, source, &ParseOptions::default())
}

/// Parse `source` as the given `language` with caller-supplied options.
///
/// If `options.previous_tree` is `Some`, tree-sitter uses it to seed an
/// incremental re-parse. The caller must have already called
/// [`tree_sitter::Tree::edit`] on the previous tree to reflect the edit that
/// produced the new source bytes.
///
/// # Panics
///
/// Panics if `erly-source` was compiled without the Cargo feature for
/// `language` (`erlang`, `elixir`, or `gleam`), if `source` exceeds the
/// crate's `u32` byte-offset domain, or on tree-sitter invariant
/// violations: the grammar being rejected by `Parser::set_language`
/// (tree-sitter runs its ABI compatibility check when the language is
/// assigned; every enabled grammar is statically linked, so a rejection
/// would be a build-configuration bug, not a runtime failure mode), or
/// `Parser::parse` returning `None` without cancellation having been set (a
/// library-level invariant). Neither tree-sitter path can be triggered by
/// user input; the `expect` calls document the contracts, not runtime
/// failure modes.
pub fn parse_with_options(
    language: Language,
    source: &str,
    options: &ParseOptions,
) -> ParsedSource {
    check_source_len(source.len());
    let ts_lang = ts_language_for(language)
        .expect("erly-source compiled without the grammar feature required for this Language");

    // Offer the previous tree for reuse only when it came from the same
    // grammar; tree-sitter's incremental path never checks producer
    // language identity itself.
    let prev = options
        .previous_tree
        .as_ref()
        .filter(|tree| *tree.language() == ts_lang);
    let tree = parse_with_language(&ts_lang, source, prev);

    let errors = collect_errors(tree.root_node(), source);
    let (green, kind_strings) = build_green_tree(tree.root_node(), source);

    ParsedSource {
        language,
        source: Arc::from(source),
        tree,
        green,
        kind_strings,
        errors,
    }
}

/// Return the tree-sitter `Language` for the given [`Language`] variant, or
/// `None` if the corresponding grammar feature is disabled.
///
/// All three grammars expose a `LANGUAGE` constant of type `LanguageFn`
/// (tree-sitter 0.26 bindgen output). We convert immediately to
/// `tree_sitter::Language` to avoid exposing `tree_sitter_language` to callers.
fn ts_language_for(lang: Language) -> Option<tree_sitter::Language> {
    match lang {
        #[cfg(feature = "erlang")]
        Language::Erlang => Some(tree_sitter_erlang::LANGUAGE.into()),
        #[cfg(not(feature = "erlang"))]
        Language::Erlang => None,
        #[cfg(feature = "elixir")]
        Language::Elixir => Some(tree_sitter_elixir::LANGUAGE.into()),
        #[cfg(not(feature = "elixir"))]
        Language::Elixir => None,
        #[cfg(feature = "gleam")]
        Language::Gleam => Some(tree_sitter_gleam::LANGUAGE.into()),
        #[cfg(not(feature = "gleam"))]
        Language::Gleam => None,
    }
}

/// Parse `source` with the grammar for `language` and return the live
/// tree-sitter tree only, skipping the [`ParsedSource`] mirrors (source
/// copy, rowan green tree, kind strings, diagnostics) that tree-only
/// consumers do not read. Crate-internal convenience for the Elixir
/// scanners.
///
/// # Panics
///
/// Panics under the same documented precondition violations as
/// [`parse_with_options`].
#[cfg(feature = "elixir")]
pub(crate) fn parse_tree(language: Language, source: &str) -> tree_sitter::Tree {
    check_source_len(source.len());
    let ts_lang = ts_language_for(language)
        .expect("erly-source compiled without the grammar feature required for this Language");
    parse_with_language(&ts_lang, source, None)
}

/// Drive a tree-sitter parser over `source`, sharing the documented
/// precondition contracts of [`parse_with_options`].
fn parse_with_language(
    ts_lang: &tree_sitter::Language,
    source: &str,
    previous: Option<&tree_sitter::Tree>,
) -> tree_sitter::Tree {
    let mut parser = tree_sitter::Parser::new();
    // `set_language` is where tree-sitter runs its ABI compatibility check.
    // Every grammar this crate links is compiled in, so a rejection would be
    // a build-configuration bug, not a runtime failure mode.
    parser
        .set_language(ts_lang)
        .expect("tree-sitter rejected the statically linked grammar at set_language");
    parser
        .parse(source, previous)
        .expect("tree-sitter produced no tree: this should not happen for any input")
}

/// Walk the tree-sitter tree and collect all `ERROR` and `MISSING` nodes.
fn collect_errors(root: tree_sitter::Node<'_>, source: &str) -> Vec<ParseError> {
    let mut errors = Vec::new();
    collect_errors_inner(root, source, &mut errors);
    errors
}

fn collect_errors_inner(node: tree_sitter::Node<'_>, source: &str, out: &mut Vec<ParseError>) {
    if !node.has_error() {
        return;
    }

    if node.is_error() {
        let start = node.start_byte() as u32;
        let end = node.end_byte() as u32;
        let text = &source[node.start_byte()..node.end_byte()];
        // Take at most 40 characters (not 40 bytes; multi-byte chars can
        // push the end past byte 40) and append the omission marker only
        // when that excerpt actually omits text.
        let excerpt_end = text
            .char_indices()
            .take(40)
            .last()
            .map(|(i, c)| i + c.len_utf8());
        let snippet: String = match excerpt_end {
            Some(safe_end) if safe_end < text.len() => format!("{}...", &text[..safe_end]),
            _ => text.to_owned(),
        };
        out.push(ParseError {
            span: ByteRange { start, end },
            message: format!("syntax error near {:?}", snippet),
        });
    } else if node.is_missing() {
        let offset = node.start_byte() as u32;
        out.push(ParseError {
            span: ByteRange {
                start: offset,
                end: offset,
            },
            message: format!("missing {:?}", node.kind()),
        });
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_errors_inner(child, source, out);
    }
}
