//! Tests for AttributeBody classification -- one test per variant shape.

use erly_source::exdoc::{AttributeBody, AttributeName, extract_docs};

// ---------------------------------------------------------------------------
// AttributeBody::String -- single-line double-quoted
// ---------------------------------------------------------------------------

#[test]
fn string_body_from_single_line_doc() {
    let src = r#"@doc "hello world""#;
    let attrs = extract_docs(src);
    assert_eq!(attrs.attributes.len(), 1);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::String("hello world".to_owned())
    );
}

#[test]
fn string_body_from_moduledoc() {
    let src = r#"@moduledoc "module description""#;
    let attrs = extract_docs(src);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::String("module description".to_owned())
    );
}

#[test]
fn string_body_from_typedoc() {
    let src = r#"@typedoc "a type description""#;
    let attrs = extract_docs(src);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::String("a type description".to_owned())
    );
}

// ---------------------------------------------------------------------------
// AttributeBody::String -- heredoc with indentation stripped
// ---------------------------------------------------------------------------

#[test]
fn string_body_from_heredoc_strips_indent() {
    // Closing """ is at 2-space indent -> strip 2 spaces from each content line.
    // Trailing '\n' is preserved: the '\n' before the closing indent belongs
    // to the last content line. A heredoc with content lines always ends
    // with '\n' (the empty `"""\n"""` heredoc yields an empty body instead).
    let src = "@moduledoc \"\"\"\n  hello\n  world\n  \"\"\"";
    let attrs = extract_docs(src);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::String("hello\nworld\n".to_owned()),
        "heredoc content: {:?}",
        attrs.attributes[0].body
    );
}

#[test]
fn string_body_from_heredoc_no_indent() {
    // Closing """ is at column 0 -> no stripping.
    // Trailing '\n' is preserved.
    let src = "@moduledoc \"\"\"\nhello\nworld\n\"\"\"";
    let attrs = extract_docs(src);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::String("hello\nworld\n".to_owned()),
        "heredoc content: {:?}",
        attrs.attributes[0].body
    );
}

#[test]
fn string_body_from_heredoc_multiline_body() {
    // Trailing '\n' is preserved.
    let src = "@doc \"\"\"\n  First paragraph.\n\n  Second paragraph.\n  \"\"\"";
    let attrs = extract_docs(src);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::String("First paragraph.\n\nSecond paragraph.\n".to_owned()),
        "heredoc content: {:?}",
        attrs.attributes[0].body
    );
}

// ---------------------------------------------------------------------------
// AttributeBody::String -- heredoc edge cases
// ---------------------------------------------------------------------------

#[test]
fn empty_heredoc_body() {
    // `@moduledoc """\n"""` -- no content between the delimiters; body is empty.
    let src = "@moduledoc \"\"\"\n\"\"\"";
    let attrs = extract_docs(src);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::String(String::new()),
        "empty heredoc body: {:?}",
        attrs.attributes[0].body
    );
}

#[test]
fn whitespace_only_heredoc_body() {
    // `@moduledoc """\n  \n  """` -- only whitespace between delimiters.
    // The closing `"""` is at 2-space indent. The content line is "  " (2
    // spaces); trim_space strips those 2 spaces, leaving just the '\n' (the
    // blank-line rule: consumed whitespace is discarded, '\n' is preserved).
    // Elixir produces "\n" for this heredoc.
    let src = "@moduledoc \"\"\"\n  \n  \"\"\"";
    let attrs = extract_docs(src);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::String("\n".to_owned()),
        "whitespace-only heredoc body: {:?}",
        attrs.attributes[0].body
    );
}

#[test]
fn non_ascii_heredoc_body() {
    // Non-ASCII content must survive heredoc indent stripping unchanged.
    // Trailing '\n' is preserved (no-indent case, closing """ at column 0).
    let src = "@doc \"\"\"\n\u{00E9}clair caf\u{00E9}\n\"\"\"";
    let attrs = extract_docs(src);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::String("\u{00E9}clair caf\u{00E9}\n".to_owned()),
        "non-ASCII heredoc body: {:?}",
        attrs.attributes[0].body
    );
}

// ---------------------------------------------------------------------------
// Heredoc trim_space semantics (Elixir elixir_tokenizer.erl:1195-1200)
// ---------------------------------------------------------------------------

#[test]
fn heredoc_trailing_newline_preserved() {
    // The '\n' before the closing indent belongs to the last content
    // line. `"""\nheredoc\n  """` must produce body `"heredoc\n"`, not
    // `"heredoc"`.
    let src = "@doc \"\"\"\nheredoc\n  \"\"\"";
    let attrs = extract_docs(src);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::String("heredoc\n".to_owned()),
        "trailing newline must be preserved: {:?}",
        attrs.attributes[0].body
    );
}

#[test]
fn heredoc_blank_line_partial_indent_stripped() {
    // A blank line with fewer indent spaces than the closing `"""`
    // should have its partial whitespace stripped down to '\n'. The previous
    // strip_prefix approach left the partial spaces in place.
    // Closing """ at 2-space indent; content blank line has only 1 space.
    let src = "@doc \"\"\"\n  foo\n \n  bar\n  \"\"\"";
    let attrs = extract_docs(src);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::String("foo\n\nbar\n".to_owned()),
        "partial-indent blank line must strip to empty: {:?}",
        attrs.attributes[0].body
    );
}

#[test]
fn heredoc_tab_indent_single_tab() {
    // Closing """ preceded by a single tab (indent_count = 1).
    // Content lines indented with 2 spaces: strip 1 horizontal-space char
    // from each (tab and space are interchangeable for counting).
    let src = "@doc \"\"\"\n  foo\n\t\"\"\"";
    let attrs = extract_docs(src);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::String(" foo\n".to_owned()),
        "tab indent of 1 should strip 1 horizontal-space char: {:?}",
        attrs.attributes[0].body
    );
}

#[test]
fn heredoc_content_tab_closing_space_indent() {
    // Reverse case: closing """ preceded by 2 spaces (indent_count = 2).
    // Content line indented with a tab (counts as 1 horizontal-space char):
    // the tab consumes 1 of the 2-strip budget; the next char is content,
    // so consumption stops there and the rest of the line is emitted as-is
    // with the second budget unit unused.
    // "\tfoo\n": consume '\t' (remaining=1), stop at 'f', emit "foo\n".
    let src = "@doc \"\"\"\n\tfoo\n  \"\"\"";
    let attrs = extract_docs(src);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::String("foo\n".to_owned()),
        "space indent counts tabs interchangeably: {:?}",
        attrs.attributes[0].body
    );
}

// ---------------------------------------------------------------------------
// AttributeBody::String -- charlist
// ---------------------------------------------------------------------------

#[test]
fn string_body_from_charlist() {
    let src = "@typedoc 'classic charlist'";
    let attrs = extract_docs(src);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::String("classic charlist".to_owned())
    );
}

#[test]
fn string_body_from_charlist_heredoc_strips_delimiters_and_indent() {
    let src = "@typedoc '''\n  hello\n  world\n  '''";
    let attrs = extract_docs(src);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::String("hello\nworld\n".to_owned())
    );

    let empty = "@typedoc '''\n'''";
    let empty_attrs = extract_docs(empty);
    assert_eq!(
        empty_attrs.attributes[0].body,
        AttributeBody::String(String::new())
    );
}

#[test]
fn heredoc_strips_opening_horizontal_whitespace_and_crlf() {
    let ws_lf = "@doc \"\"\"   \t\n  hello\n  \"\"\"";
    assert_eq!(
        extract_docs(ws_lf).attributes[0].body,
        AttributeBody::String("hello\n".to_owned())
    );

    let crlf = "@doc \"\"\"\r\n  hello\r\n  \"\"\"";
    assert_eq!(
        extract_docs(crlf).attributes[0].body,
        AttributeBody::String("hello\r\n".to_owned())
    );

    let ws_crlf = "@doc \"\"\" \t \r\n  hello\r\n  \"\"\"";
    assert_eq!(
        extract_docs(ws_crlf).attributes[0].body,
        AttributeBody::String("hello\r\n".to_owned())
    );

    let empty_ws_crlf = "@doc \"\"\" \t \r\n\"\"\"";
    assert_eq!(
        extract_docs(empty_ws_crlf).attributes[0].body,
        AttributeBody::String(String::new())
    );

    let charlist_crlf = "@typedoc '''  \r\n  hello\r\n  '''";
    assert_eq!(
        extract_docs(charlist_crlf).attributes[0].body,
        AttributeBody::String("hello\r\n".to_owned())
    );
}

// ---------------------------------------------------------------------------
// AttributeBody::Hidden
// ---------------------------------------------------------------------------

#[test]
fn hidden_from_doc_false() {
    let src = "@doc false";
    let attrs = extract_docs(src);
    assert_eq!(attrs.attributes.len(), 1);
    assert_eq!(attrs.attributes[0].body, AttributeBody::Hidden);
}

#[test]
fn hidden_from_moduledoc_false() {
    let src = "@moduledoc false";
    let attrs = extract_docs(src);
    assert_eq!(attrs.attributes[0].body, AttributeBody::Hidden);
}

#[test]
fn hidden_from_doc_colon_false() {
    // @doc :false (explicit colon form) also maps to Hidden.
    let src = "@doc :false";
    let attrs = extract_docs(src);
    assert_eq!(attrs.attributes.len(), 1);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::Hidden,
        "@doc :false should be Hidden; got {:?}",
        attrs.attributes[0].body
    );
}

// ---------------------------------------------------------------------------
// AttributeBody::Other -- keyword list
// ---------------------------------------------------------------------------

#[test]
fn other_from_keyword_list() {
    let src = r#"@doc since: "1.0""#;
    let attrs = extract_docs(src);
    assert_eq!(attrs.attributes[0].name, AttributeName::Doc);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::Other("since: \"1.0\"".to_owned()),
        "the raw keyword list is retained verbatim; got {:?}",
        attrs.attributes[0].body
    );
}

// ---------------------------------------------------------------------------
// AttributeBody::Other -- @spec binary_operator
// ---------------------------------------------------------------------------

#[test]
fn other_from_spec_signature() {
    let src = "@spec foo(integer()) :: integer()";
    let attrs = extract_docs(src);
    assert_eq!(attrs.attributes[0].name, AttributeName::Spec);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::Other("foo(integer()) :: integer()".to_owned()),
        "the raw spec signature is retained verbatim; got {:?}",
        attrs.attributes[0].body
    );
}

// ---------------------------------------------------------------------------
// AttributeBody::Other -- sigils fall through
// ---------------------------------------------------------------------------

#[test]
fn other_from_sigil_uppercase_s() {
    let src = r#"@doc ~S"raw string""#;
    let attrs = extract_docs(src);
    assert!(
        matches!(&attrs.attributes[0].body, AttributeBody::Other(_)),
        "~S sigil should be Other; got {:?}",
        attrs.attributes[0].body
    );
}

#[test]
fn other_from_sigil_lowercase_s() {
    let src = r#"@doc ~s"interpolated string""#;
    let attrs = extract_docs(src);
    assert!(
        matches!(&attrs.attributes[0].body, AttributeBody::Other(_)),
        "~s sigil should be Other; got {:?}",
        attrs.attributes[0].body
    );
}

// ---------------------------------------------------------------------------
// AttributeBody::Other -- explicit true does NOT map to Hidden
// ---------------------------------------------------------------------------

#[test]
fn other_from_doc_true() {
    // @doc true is not the canonical "hide" shape; surfaces as Other("true").
    let src = "@doc true";
    let attrs = extract_docs(src);
    assert!(
        matches!(&attrs.attributes[0].body, AttributeBody::Other(_)),
        "@doc true should be Other, not Hidden; got {:?}",
        attrs.attributes[0].body
    );
    if let AttributeBody::Other(text) = &attrs.attributes[0].body {
        assert_eq!(text, "true");
    }
}

#[test]
fn other_from_doc_nil() {
    // @doc nil is accepted by the Elixir compiler (means "no doc, explicitly")
    // but is not the canonical "hide" shape -- surfaces as Other("nil"),
    // distinct from Hidden. The comprehensive fixture exercises this shape;
    // this is the dedicated unit-level assertion.
    let src = "@doc nil";
    let attrs = extract_docs(src);
    assert!(
        matches!(&attrs.attributes[0].body, AttributeBody::Other(_)),
        "@doc nil should be Other, not Hidden; got {:?}",
        attrs.attributes[0].body
    );
    if let AttributeBody::Other(text) = &attrs.attributes[0].body {
        assert_eq!(text, "nil");
    }
}

// ---------------------------------------------------------------------------
// Non-ASCII content preserved
// ---------------------------------------------------------------------------

#[test]
fn non_ascii_content_preserved_in_string_body() {
    // U+00E9 is 'e' with acute (cafe).
    let src = "@doc \"caf\u{00E9} au lait\"";
    let attrs = extract_docs(src);
    if let AttributeBody::String(body) = &attrs.attributes[0].body {
        assert!(
            body.contains('\u{00E9}'),
            "expected U+00E9 in body: {body:?}"
        );
    } else {
        panic!("expected String body; got {:?}", attrs.attributes[0].body);
    }
}

// ---------------------------------------------------------------------------
// Escape sequences NOT processed
// ---------------------------------------------------------------------------

#[test]
fn escape_sequences_not_processed_in_string_body() {
    // The source contains the literal two characters '\' and 'n', not a newline.
    // After extraction, the body must still contain the literal '\n' pair.
    let src = r#"@doc "hello\nworld""#;
    let attrs = extract_docs(src);
    if let AttributeBody::String(body) = &attrs.attributes[0].body {
        assert!(
            body.contains("\\n"),
            "expected literal \\\\n in body (not a real newline): {body:?}"
        );
        assert!(
            !body.contains('\n'),
            "body must not contain a real newline: {body:?}"
        );
    } else {
        panic!("expected String body; got {:?}", attrs.attributes[0].body);
    }
}

// ---------------------------------------------------------------------------
// Source with a syntax error still surfaces recoverable attributes
// ---------------------------------------------------------------------------

#[test]
fn syntax_error_in_unrelated_code_does_not_drop_attributes() {
    // `def bad_syntax(` is an intentional parse error between the two
    // attributes.
    let src = "@doc \"valid\"\ndef bad_syntax(\n@spec foo() :: :ok";
    let attrs = extract_docs(src);
    // We expect both the @doc and the @spec to be surfaced even though the
    // surrounding def is malformed. tree-sitter recovers; we walk the result.
    assert_eq!(attrs.attributes.len(), 2, "got {:?}", attrs.attributes);
    assert_eq!(attrs.attributes[0].name, AttributeName::Doc);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::String("valid".to_owned())
    );
    assert_eq!(attrs.attributes[1].name, AttributeName::Spec);
    assert_eq!(
        attrs.attributes[1].body,
        AttributeBody::Other("foo() :: :ok".to_owned())
    );
}

// ---------------------------------------------------------------------------
// Nested defmodule: all attributes surfaced regardless of depth
// ---------------------------------------------------------------------------

#[test]
fn nested_defmodule_attributes_all_surfaced() {
    let src = "defmodule Outer do\n  @doc \"outer\"\n  defmodule Inner do\n    @doc \"inner\"\n  end\nend";
    let attrs = extract_docs(src);
    assert_eq!(
        attrs.attributes.len(),
        2,
        "expected 2 @doc attributes (outer + inner); got {:?}",
        attrs.attributes
    );
    // Both bodies surface with their own identities, in source order.
    assert_eq!(attrs.attributes[0].name, AttributeName::Doc);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::String("outer".to_owned())
    );
    assert_eq!(attrs.attributes[0].start_line, 2);
    assert_eq!(attrs.attributes[1].name, AttributeName::Doc);
    assert_eq!(
        attrs.attributes[1].body,
        AttributeBody::String("inner".to_owned())
    );
    assert_eq!(attrs.attributes[1].start_line, 4);
}

// ---------------------------------------------------------------------------
// Attribute outside any defmodule is surfaced
// ---------------------------------------------------------------------------

#[test]
fn attribute_outside_defmodule_is_surfaced() {
    let src = "@doc \"top-level\"";
    let attrs = extract_docs(src);
    assert_eq!(
        attrs.attributes.len(),
        1,
        "top-level @doc should be surfaced; got {:?}",
        attrs.attributes
    );
}
