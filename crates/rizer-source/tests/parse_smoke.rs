//! Smoke tests: each fixture parses without errors, and the green tree has
//! a sensible root and non-zero node count.

use rizer_source::{ByteRange, Language, LineColumn, LineMap, SyntaxNode, parse};

fn smoke(language: Language, source: &str) {
    let parsed = parse(language, source);
    assert!(
        parsed.errors.is_empty(),
        "unexpected parse errors for {:?}: {:?}",
        language,
        parsed.errors
    );
    // The green tree must have at least one node (the root).
    let root = SyntaxNode::new_root(parsed.green.clone());
    assert!(
        root.text_range().len() > 0.into() || source.is_empty(),
        "green tree root has zero length for non-empty source"
    );
    // kind_strings must not be empty.
    assert!(
        !parsed.kind_strings.is_empty(),
        "kind_strings must not be empty"
    );
    // The root kind string should be the grammar's top-level node name.
    let root_kind = &parsed.kind_strings[0];
    assert!(!root_kind.is_empty(), "root kind string must not be empty");
}

// --- Erlang fixtures ---

#[test]
fn erlang_hello_smoke() {
    smoke(Language::Erlang, include_str!("fixtures/erlang/hello.erl"));
}

#[test]
fn erlang_arith_smoke() {
    smoke(Language::Erlang, include_str!("fixtures/erlang/arith.erl"));
}

#[test]
fn erlang_case_expr_smoke() {
    smoke(
        Language::Erlang,
        include_str!("fixtures/erlang/case_expr.erl"),
    );
}

// --- Elixir fixtures ---

#[test]
fn elixir_hello_smoke() {
    smoke(Language::Elixir, include_str!("fixtures/elixir/hello.ex"));
}

#[test]
fn elixir_pipe_smoke() {
    smoke(Language::Elixir, include_str!("fixtures/elixir/pipe.ex"));
}

#[test]
fn elixir_case_expr_smoke() {
    smoke(
        Language::Elixir,
        include_str!("fixtures/elixir/case_expr.ex"),
    );
}

// --- Gleam fixtures ---

#[test]
fn gleam_hello_smoke() {
    smoke(Language::Gleam, include_str!("fixtures/gleam/hello.gleam"));
}

#[test]
fn gleam_option_smoke() {
    smoke(Language::Gleam, include_str!("fixtures/gleam/option.gleam"));
}

#[test]
fn gleam_result_smoke() {
    smoke(Language::Gleam, include_str!("fixtures/gleam/result.gleam"));
}

// --- Structural assertions ---

#[test]
fn erlang_hello_root_is_source_file() {
    let parsed = parse(Language::Erlang, include_str!("fixtures/erlang/hello.erl"));
    assert_eq!(parsed.kind_strings[0], "source_file");
}

#[test]
fn elixir_hello_root_is_source() {
    let parsed = parse(Language::Elixir, include_str!("fixtures/elixir/hello.ex"));
    // tree-sitter-elixir uses "source" as the root node kind.
    assert_eq!(parsed.kind_strings[0], "source");
}

#[test]
fn gleam_hello_root_is_source_file() {
    let parsed = parse(Language::Gleam, include_str!("fixtures/gleam/hello.gleam"));
    // tree-sitter-gleam uses "source_file" as the root node kind.
    assert_eq!(parsed.kind_strings[0], "source_file");
}

#[test]
fn erlang_arith_has_three_function_clauses() {
    // positive/1 has two clauses (guard + catch-all); doubled/1 has one clause.
    let parsed = parse(Language::Erlang, include_str!("fixtures/erlang/arith.erl"));
    let count = parsed
        .kind_strings
        .iter()
        .filter(|k| k.as_str() == "function_clause")
        .count();
    assert_eq!(
        count, 3,
        "expected 3 function_clause nodes (positive/1 x2, doubled/1 x1)"
    );
}

#[test]
fn gleam_option_has_type_definition() {
    let parsed = parse(Language::Gleam, include_str!("fixtures/gleam/option.gleam"));
    // tree-sitter-gleam names the custom type declaration node "type_definition".
    let has_type_def = parsed.kind_strings.iter().any(|k| k == "type_definition");
    assert!(
        has_type_def,
        "expected a 'type_definition' node in option.gleam"
    );
}

// --- Span / LineMap integration ---

/// Parse `hello.erl` and verify that `LineMap` translates byte offsets to the
/// expected (line, column) positions. Pins the integration of `parse` +
/// `LineMap` so a regression in either surface is caught.
///
/// hello.erl layout (1-based lines, 1-based columns, UTF-8 bytes):
/// ```text
/// line 1: %% hello.erl -- single function, exports hello/0.   (49 bytes)
/// line 2: -module(hello).                                       (15 bytes)
/// line 3: -export([hello/0]).                                   (19 bytes)
/// line 4: (empty)
/// line 5: hello() ->                                            (10 bytes)
/// line 6:     "Hello, world!".                                  (20 bytes)
/// line 7: (trailing newline -> empty last line)
/// ```
#[test]
fn span_translation_for_hello_erl() {
    let source = include_str!("fixtures/erlang/hello.erl");
    let parsed = parse(Language::Erlang, source);
    let lm = LineMap::new(source);

    // 1. Root node covers the whole source: byte 0 to byte 119 (total bytes).
    //    line_column(0) -> line 1, col 1.
    //    line_column(119) -> line 7, col 1 (position after trailing newline).
    let root = parsed.tree.root_node();
    assert_eq!(root.start_byte(), 0);
    assert_eq!(root.end_byte(), source.len());
    assert_eq!(lm.line_column(0), LineColumn { line: 1, column: 1 });
    assert_eq!(
        lm.line_column(source.len() as u32),
        LineColumn { line: 7, column: 1 }
    );

    // 2. The `-` that opens `-module(hello).` is at byte 50: line 2, col 1.
    //    The `h` of `hello` inside it is at byte 58: line 2, col 9.
    assert_eq!(lm.line_column(50), LineColumn { line: 2, column: 1 });
    assert_eq!(lm.line_column(58), LineColumn { line: 2, column: 9 });

    // 3. The `hello` function definition starts at byte 87: line 5, col 1.
    assert_eq!(lm.line_column(87), LineColumn { line: 5, column: 1 });

    // 4. Round-trip: offset -> line_column -> offset for the positions above.
    for byte_offset in [0u32, 50, 58, 87] {
        let lc = lm.line_column(byte_offset);
        assert_eq!(
            lm.offset(lc),
            Some(byte_offset),
            "round-trip failed at byte {byte_offset}"
        );
    }

    // 5. The root ByteRange round-trips through LineMap::range.
    let (start_lc, end_lc) = lm.range(ByteRange {
        start: root.start_byte() as u32,
        end: root.end_byte() as u32,
    });
    assert_eq!(start_lc, LineColumn { line: 1, column: 1 });
    assert_eq!(end_lc, LineColumn { line: 7, column: 1 });
}

#[test]
fn empty_source_parses_for_each_language() {
    // Regression: rowan's GreenNodeBuilder::finish used to panic on empty
    // input because build_green_tree emitted a single token for the
    // zero-child root with no enclosing start_node/finish_node. The
    // empty-source path now wraps the root explicitly.
    for language in [Language::Erlang, Language::Elixir, Language::Gleam] {
        let parsed = parse(language, "");
        assert!(
            parsed.errors.is_empty(),
            "{:?} empty parse had errors",
            language
        );
        let root = SyntaxNode::new_root(parsed.green.clone());
        assert_eq!(root.text_range().len(), 0.into());
        assert!(
            !parsed.kind_strings.is_empty(),
            "{:?} empty parse produced no kind strings",
            language
        );
    }
}
