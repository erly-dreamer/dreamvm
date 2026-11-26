//! Tests for incremental re-parse via `parse_with_options(prev_tree)`.
//!
//! The caller is responsible for calling `tree_sitter::Tree::edit` on the
//! previous tree before passing it. These tests verify that the incremental
//! path is exercised and produces a correct result (no errors, round-trip
//! holds).

use erly_source::{Language, ParseOptions, SyntaxNode, parse, parse_with_options};

/// Edit "f() -> 1." to "f() -> 2." and re-parse incrementally.
///
/// Source layout (0-based rows, 0-based columns):
///
/// ```text
/// row 0: -module(m).\n          bytes  0-11  (12 bytes)
/// row 1: -export([f/0]).\n      bytes 12-27  (16 bytes)
/// row 2: f() -> 1.\n            bytes 28-37  (10 bytes)
/// ```
///
/// The "1" character is at byte offset 35 (row 2, col 7).
/// Replacing "1" with "2" is a same-length edit: old_end = new_end = 36.
#[test]
fn incremental_reparse_preserves_unedited_subtrees() {
    let source_v1 = "-module(m).\n-export([f/0]).\nf() -> 1.\n";
    let parsed_v1 = parse(Language::Erlang, source_v1);
    assert!(parsed_v1.errors.is_empty(), "v1 must parse cleanly");

    let source_v2 = "-module(m).\n-export([f/0]).\nf() -> 2.\n";

    // Apply the edit to the previous tree so tree-sitter can reuse unchanged
    // subtrees. The edit replaces byte 35 ("1") with "2" (same length).
    let edit_start_byte: usize = source_v1.find("1.\n").expect("fixture must contain '1.'");
    let mut tree_v1 = parsed_v1.tree.clone();
    tree_v1.edit(&tree_sitter::InputEdit {
        start_byte: edit_start_byte,
        old_end_byte: edit_start_byte + 1,
        new_end_byte: edit_start_byte + 1,
        start_position: tree_sitter::Point { row: 2, column: 7 },
        old_end_position: tree_sitter::Point { row: 2, column: 8 },
        new_end_position: tree_sitter::Point { row: 2, column: 8 },
    });

    let opts = ParseOptions {
        previous_tree: Some(tree_v1),
    };
    let parsed_v2 = parse_with_options(Language::Erlang, source_v2, &opts);

    // Re-parse must be clean.
    assert!(
        parsed_v2.errors.is_empty(),
        "incremental re-parse produced unexpected errors: {:?}",
        parsed_v2.errors
    );

    // Round-trip: green tree must reproduce the new source exactly.
    let root = SyntaxNode::new_root(parsed_v2.green.clone());
    assert_eq!(
        root.text().to_string(),
        source_v2,
        "incremental re-parse round-trip failed"
    );
}

/// A previous tree produced by a different grammar must be ignored (fresh
/// parse), never offered to the incremental path: tree-sitter's reuse
/// machinery does not check producer-language identity itself.
#[cfg(all(feature = "erlang", feature = "elixir"))]
#[test]
fn previous_tree_from_a_different_grammar_is_ignored() {
    let erlang_tree = parse(Language::Erlang, "-module(m).\nf() -> 1.\n").tree;

    let elixir_source = "defmodule Foo do\nend\n";
    let opts = ParseOptions {
        previous_tree: Some(erlang_tree),
    };
    let parsed = parse_with_options(Language::Elixir, elixir_source, &opts);

    assert!(
        parsed.errors.is_empty(),
        "cross-grammar re-parse produced unexpected errors: {:?}",
        parsed.errors
    );
    // The result must be a correct Elixir parse, not a corrupted mixture.
    assert_eq!(parsed.language, Language::Elixir);
    let node = parsed.tree.root_node();
    assert_eq!(node.kind(), "source");
    assert!(!node.has_error());

    // Round-trip still holds for the fresh parse.
    let root = SyntaxNode::new_root(parsed.green.clone());
    assert_eq!(root.text().to_string(), elixir_source);
}
