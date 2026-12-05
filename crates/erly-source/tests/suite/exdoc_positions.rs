//! Tests for span / start_line / end_line accuracy.

use erly_source::exdoc::{AttributeBody, extract_docs};

// ---------------------------------------------------------------------------
// Single-line attribute: start_line == end_line
// ---------------------------------------------------------------------------

#[test]
fn single_line_attribute_start_equals_end_line() {
    let src = r#"@doc "hello""#;
    let attrs = extract_docs(src);
    assert_eq!(attrs.attributes.len(), 1);
    let attr = &attrs.attributes[0];
    assert_eq!(
        attr.start_line, attr.end_line,
        "single-line: start_line={} end_line={}",
        attr.start_line, attr.end_line
    );
    assert_eq!(attr.start_line, 1);
}

#[test]
fn single_line_attribute_on_second_line() {
    let src = "defmodule Foo do\n  @doc \"hello\"\nend";
    let attrs = extract_docs(src);
    assert_eq!(attrs.attributes.len(), 1);
    let attr = &attrs.attributes[0];
    assert_eq!(attr.start_line, 2, "expected start_line=2");
    assert_eq!(attr.end_line, 2, "expected end_line=2");
}

// ---------------------------------------------------------------------------
// Heredoc: end_line > start_line
// ---------------------------------------------------------------------------

#[test]
fn heredoc_end_line_greater_than_start_line() {
    let src = "@moduledoc \"\"\"\n  hello\n  world\n  \"\"\"";
    let attrs = extract_docs(src);
    assert_eq!(attrs.attributes.len(), 1);
    let attr = &attrs.attributes[0];
    assert_eq!(attr.start_line, 1, "heredoc starts on line 1");
    assert!(
        attr.end_line > attr.start_line,
        "heredoc: end_line {} should be > start_line {}",
        attr.end_line,
        attr.start_line
    );
}

// ---------------------------------------------------------------------------
// ByteRange matches the unary_operator's source bytes
// ---------------------------------------------------------------------------

#[test]
fn span_byte_range_covers_at_sign_through_argument() {
    let src = r#"@doc "hello""#;
    let attrs = extract_docs(src);
    let span = attrs.attributes[0].span;
    // The span must start at byte 0 (the `@`) and its exclusive end must be
    // one past the last byte of the string.
    assert_eq!(span.start, 0, "span.start must be 0 (the @ byte)");
    assert_eq!(
        span.end as usize,
        src.len(),
        "span.end must cover the full unary_operator: src.len()={}",
        src.len()
    );
    // Confirm the slice matches the source.
    let slice = &src[span.start as usize..span.end as usize];
    assert_eq!(slice, src);
}

#[test]
fn span_byte_range_with_preceding_code() {
    let src = "x = 1\n@doc \"hello\"";
    let attrs = extract_docs(src);
    assert_eq!(attrs.attributes.len(), 1);
    let span = attrs.attributes[0].span;
    let slice = &src[span.start as usize..span.end as usize];
    assert_eq!(slice, "@doc \"hello\"");
}

// ---------------------------------------------------------------------------
// Multiple attributes in source order
// ---------------------------------------------------------------------------

#[test]
fn multiple_attributes_in_source_order() {
    let src = "@doc \"first\"\n@moduledoc \"second\"\n@spec foo() :: :ok";
    let attrs = extract_docs(src);
    assert_eq!(
        attrs.attributes.len(),
        3,
        "expected 3 attributes; got {:?}",
        attrs.attributes
    );
    // Check they are in source order by start_line.
    assert_eq!(attrs.attributes[0].start_line, 1);
    assert_eq!(attrs.attributes[1].start_line, 2);
    assert_eq!(attrs.attributes[2].start_line, 3);
}

#[test]
fn multiple_attributes_source_order_by_body() {
    let src = "@doc \"first\"\n@doc \"second\"\n@doc \"third\"";
    let attrs = extract_docs(src);
    assert_eq!(attrs.attributes.len(), 3);
    let bodies: Vec<_> = attrs
        .attributes
        .iter()
        .map(|a| match &a.body {
            erly_source::exdoc::AttributeBody::String(s) => s.as_str(),
            _ => "",
        })
        .collect();
    assert_eq!(bodies, &["first", "second", "third"]);
}

// ---------------------------------------------------------------------------
// Heredoc byte range includes closing triple-quote
// ---------------------------------------------------------------------------

#[test]
fn heredoc_span_covers_closing_triple_quote() {
    let src = "@doc \"\"\"\n  body\n  \"\"\"";
    let attrs = extract_docs(src);
    let span = attrs.attributes[0].span;
    let slice = &src[span.start as usize..span.end as usize];
    // The slice must start with `@` and end with `"""`
    assert!(slice.starts_with('@'), "span must start with @");
    assert!(slice.ends_with("\"\"\""), "span must end with triple-quote");
    // Also confirm body was properly extracted (trailing '\n' preserved per
    // Elixir heredoc semantics).
    assert_eq!(
        attrs.attributes[0].body,
        AttributeBody::String("body\n".to_owned())
    );
}
