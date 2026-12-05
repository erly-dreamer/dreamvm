//! Smoke tests: each fixture parses without errors, and the green tree has
//! a sensible root and non-zero node count.

#[cfg(any(feature = "erlang", feature = "elixir", feature = "gleam"))]
use erly_source::Language;
#[cfg(feature = "erlang")]
use erly_source::{ByteRange, LineColumn, LineMap};
use erly_source::{SyntaxNode, parse};

fn legacy_owned_kind_sequence(tree: &tree_sitter::Tree, source: &str) -> Vec<String> {
    fn emit_gap(start: usize, end: usize, kinds: &mut Vec<String>) {
        if start < end {
            kinds.push("$gap".to_owned());
        }
    }

    fn walk(node: tree_sitter::Node<'_>, kinds: &mut Vec<String>, cursor_byte: &mut usize) {
        emit_gap(*cursor_byte, node.start_byte(), kinds);
        kinds.push(node.kind().to_owned());
        if node.child_count() == 0 {
            *cursor_byte = node.end_byte();
            return;
        }

        let mut inner_byte = node.start_byte();
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            walk(child, kinds, &mut inner_byte);
        }
        emit_gap(inner_byte, node.end_byte(), kinds);
        *cursor_byte = node.end_byte();
    }

    let mut kinds = Vec::new();
    let mut cursor_byte = 0;
    walk(tree.root_node(), &mut kinds, &mut cursor_byte);
    emit_gap(cursor_byte, source.len(), &mut kinds);
    kinds
}

#[cfg(any(feature = "erlang", feature = "elixir", feature = "gleam"))]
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
    // The root kind string must be present; the exact grammar-specific root
    // name is pinned by the dedicated `*_root_is_*` tests below.
    let root_kind = &parsed.kind_strings[0];
    assert!(!root_kind.is_empty(), "root kind string must not be empty");
}

// --- Erlang fixtures ---

#[cfg(feature = "erlang")]
#[test]
fn erlang_hello_smoke() {
    smoke(
        Language::Erlang,
        include_str!("../fixtures/erlang/hello.erl"),
    );
}

#[cfg(feature = "erlang")]
#[test]
fn erlang_arith_smoke() {
    smoke(
        Language::Erlang,
        include_str!("../fixtures/erlang/arith.erl"),
    );
}

#[cfg(feature = "erlang")]
#[test]
fn erlang_case_expr_smoke() {
    smoke(
        Language::Erlang,
        include_str!("../fixtures/erlang/case_expr.erl"),
    );
}

// --- Elixir fixtures ---

#[cfg(feature = "elixir")]
#[test]
fn elixir_hello_smoke() {
    smoke(
        Language::Elixir,
        include_str!("../fixtures/elixir/hello.ex"),
    );
}

#[cfg(feature = "elixir")]
#[test]
fn elixir_pipe_smoke() {
    smoke(Language::Elixir, include_str!("../fixtures/elixir/pipe.ex"));
}

#[cfg(feature = "elixir")]
#[test]
fn elixir_case_expr_smoke() {
    smoke(
        Language::Elixir,
        include_str!("../fixtures/elixir/case_expr.ex"),
    );
}

// --- Gleam fixtures ---

#[cfg(feature = "gleam")]
#[test]
fn gleam_hello_smoke() {
    smoke(
        Language::Gleam,
        include_str!("../fixtures/gleam/hello.gleam"),
    );
}

#[cfg(feature = "gleam")]
#[test]
fn gleam_option_smoke() {
    smoke(
        Language::Gleam,
        include_str!("../fixtures/gleam/option.gleam"),
    );
}

#[cfg(feature = "gleam")]
#[test]
fn gleam_result_smoke() {
    smoke(
        Language::Gleam,
        include_str!("../fixtures/gleam/result.gleam"),
    );
}

// --- Structural assertions ---

#[cfg(feature = "erlang")]
#[test]
fn erlang_hello_root_is_source_file() {
    let parsed = parse(
        Language::Erlang,
        include_str!("../fixtures/erlang/hello.erl"),
    );
    assert_eq!(parsed.kind_strings[0], "source_file");
}

#[cfg(feature = "elixir")]
#[test]
fn elixir_hello_root_is_source() {
    let parsed = parse(
        Language::Elixir,
        include_str!("../fixtures/elixir/hello.ex"),
    );
    // tree-sitter-elixir uses "source" as the root node kind.
    assert_eq!(parsed.kind_strings[0], "source");
}

#[cfg(feature = "gleam")]
#[test]
fn gleam_hello_root_is_source_file() {
    let parsed = parse(
        Language::Gleam,
        include_str!("../fixtures/gleam/hello.gleam"),
    );
    // tree-sitter-gleam uses "source_file" as the root node kind.
    assert_eq!(parsed.kind_strings[0], "source_file");
}

#[cfg(feature = "erlang")]
#[test]
fn erlang_arith_has_three_function_clauses() {
    // positive/1 has two clauses (guard + catch-all); doubled/1 has one clause.
    let parsed = parse(
        Language::Erlang,
        include_str!("../fixtures/erlang/arith.erl"),
    );
    let count = parsed
        .kind_strings
        .iter()
        .filter(|&&kind| kind == "function_clause")
        .count();
    assert_eq!(
        count, 3,
        "expected 3 function_clause nodes (positive/1 x2, doubled/1 x1)"
    );
}

#[cfg(feature = "gleam")]
#[test]
fn gleam_option_has_type_definition() {
    let parsed = parse(
        Language::Gleam,
        include_str!("../fixtures/gleam/option.gleam"),
    );
    // tree-sitter-gleam names the custom type declaration node "type_definition".
    let has_type_def = parsed.kind_strings.contains(&"type_definition");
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
#[cfg(feature = "erlang")]
#[test]
fn span_translation_for_hello_erl() {
    let source = include_str!("../fixtures/erlang/hello.erl");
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

    // 5. The root ByteRange converts forward through LineMap::range.
    let (start_lc, end_lc) = lm.range(ByteRange {
        start: root.start_byte() as u32,
        end: root.end_byte() as u32,
    });
    assert_eq!(start_lc, LineColumn { line: 1, column: 1 });
    assert_eq!(end_lc, LineColumn { line: 7, column: 1 });
}

#[test]
fn empty_source_parses_for_each_enabled_language() {
    // Regression: rowan's GreenNodeBuilder::finish used to panic on empty
    // input because build_green_tree emitted a single token for the
    // zero-child root with no enclosing start_node/finish_node. The
    // empty-source path now wraps the root explicitly. With no grammar
    // feature selected the array is empty and the loop is vacuous.
    let languages = [
        #[cfg(feature = "erlang")]
        Language::Erlang,
        #[cfg(feature = "elixir")]
        Language::Elixir,
        #[cfg(feature = "gleam")]
        Language::Gleam,
    ];
    for language in languages {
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

#[cfg(feature = "erlang")]
#[test]
fn erlang_file_preserves_boundary_whitespace() {
    for source in [" \t\r\n-module(hello).\n \t", " \t\r\n"] {
        let parsed = parse(Language::Erlang, source);
        assert!(parsed.errors.is_empty());
        let root = SyntaxNode::new_root(parsed.green);
        assert_eq!(root.text().to_string(), source);
        assert_eq!(parsed.kind_strings.first(), Some(&"source_file"));
    }
}

#[test]
fn static_kind_sequence_matches_owned_representation_for_every_grammar() {
    let cases = [
        #[cfg(feature = "erlang")]
        (
            Language::Erlang,
            include_str!("../fixtures/erlang/arith.erl"),
        ),
        #[cfg(feature = "elixir")]
        (Language::Elixir, include_str!("../fixtures/elixir/pipe.ex")),
        #[cfg(feature = "gleam")]
        (
            Language::Gleam,
            include_str!("../fixtures/gleam/option.gleam"),
        ),
    ];
    for (language, source) in cases {
        let parsed = parse(language, source);
        let legacy = legacy_owned_kind_sequence(&parsed.tree, source);
        assert_eq!(
            parsed.kind_strings,
            legacy.iter().map(String::as_str).collect::<Vec<_>>(),
            "kind sequence changed for {language:?}"
        );
    }
}

#[cfg(feature = "erlang")]
#[test]
fn kind_names_and_gap_sentinel_reuse_static_storage() {
    fn require_static(_: &'static str) {}

    let source = "-module(static_kinds).\n\nfirst() -> ok.\nsecond() -> ok.\n";
    let parsed = parse(Language::Erlang, source);
    for &kind in &parsed.kind_strings {
        require_static(kind);
    }
    assert_eq!(
        parsed.kind_strings[0].as_ptr(),
        parsed.tree.root_node().kind().as_ptr(),
        "root kind should be the grammar-owned static string"
    );

    let gap_pointers: Vec<_> = parsed
        .kind_strings
        .iter()
        .filter(|&&kind| kind == "$gap")
        .map(|kind| kind.as_ptr())
        .collect();
    assert!(
        gap_pointers.len() > 1,
        "fixture should contain several gaps"
    );
    assert!(
        gap_pointers
            .iter()
            .all(|pointer| *pointer == gap_pointers[0]),
        "every gap should reuse one static sentinel"
    );
}
