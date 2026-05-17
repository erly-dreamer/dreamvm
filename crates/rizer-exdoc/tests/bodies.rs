//! Tests for AttributeBody classification -- one test per variant shape.

use rizer_exdoc::{AttributeBody, extract_docs};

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
    let src = "@moduledoc \"\"\"\n  hello\n  world\n  \"\"\"";
    let attrs = extract_docs(src);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::String("hello\nworld".to_owned()),
        "heredoc content: {:?}",
        attrs.attributes[0].body
    );
}

#[test]
fn string_body_from_heredoc_no_indent() {
    // Closing """ is at column 0 -> no stripping.
    let src = "@moduledoc \"\"\"\nhello\nworld\n\"\"\"";
    let attrs = extract_docs(src);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::String("hello\nworld".to_owned()),
        "heredoc content: {:?}",
        attrs.attributes[0].body
    );
}

#[test]
fn string_body_from_heredoc_multiline_body() {
    let src = "@doc \"\"\"\n  First paragraph.\n\n  Second paragraph.\n  \"\"\"";
    let attrs = extract_docs(src);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::String("First paragraph.\n\nSecond paragraph.".to_owned()),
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
    // The closing `"""` is at 2-space indent; stripping yields empty string.
    let src = "@moduledoc \"\"\"\n  \n  \"\"\"";
    let attrs = extract_docs(src);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::String(String::new()),
        "whitespace-only heredoc body: {:?}",
        attrs.attributes[0].body
    );
}

#[test]
fn non_ascii_heredoc_body() {
    // Non-ASCII content must survive heredoc indent stripping unchanged.
    let src = "@doc \"\"\"\n\u{00E9}clair caf\u{00E9}\n\"\"\"";
    let attrs = extract_docs(src);
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::String("\u{00E9}clair caf\u{00E9}".to_owned()),
        "non-ASCII heredoc body: {:?}",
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
    assert!(
        matches!(&attrs.attributes[0].body, AttributeBody::Other(_)),
        "keyword list should be Other; got {:?}",
        attrs.attributes[0].body
    );
    if let AttributeBody::Other(text) = &attrs.attributes[0].body {
        assert!(
            text.contains("since"),
            "expected 'since' in Other body: {text:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// AttributeBody::Other -- @spec binary_operator
// ---------------------------------------------------------------------------

#[test]
fn other_from_spec_signature() {
    let src = "@spec foo(integer()) :: integer()";
    let attrs = extract_docs(src);
    assert!(
        matches!(&attrs.attributes[0].body, AttributeBody::Other(_)),
        "spec signature should be Other; got {:?}",
        attrs.attributes[0].body
    );
    if let AttributeBody::Other(text) = &attrs.attributes[0].body {
        assert!(
            text.contains("::"),
            "expected '::' in spec Other body: {text:?}"
        );
    }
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
    // The `def bad_syntax( intentional parse error.
    let src = "@doc \"valid\"\ndef bad_syntax(\n@spec foo() :: :ok";
    let attrs = extract_docs(src);
    // We expect at least the @doc and @spec to be surfaced even though the
    // surrounding def is malformed. tree-sitter recovers; we walk the result.
    assert!(
        !attrs.attributes.is_empty(),
        "expected at least one attribute after syntax error; got {:?}",
        attrs.attributes
    );
    let has_doc = attrs
        .attributes
        .iter()
        .any(|a| matches!(&a.body, AttributeBody::String(s) if s == "valid"));
    assert!(has_doc, "expected @doc \"valid\" to be surfaced");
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
