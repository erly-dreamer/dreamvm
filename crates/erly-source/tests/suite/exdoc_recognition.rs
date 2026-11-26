//! Tests for attribute recognition -- which names are surfaced and which are not.

use erly_source::exdoc::{AttributeName, extract_docs, probe};

// ---------------------------------------------------------------------------
// Recognised names
// ---------------------------------------------------------------------------

#[test]
fn doc_is_recognised() {
    let src = r#"@doc "hello""#;
    let attrs = extract_docs(src);
    assert_eq!(attrs.attributes.len(), 1);
    assert_eq!(attrs.attributes[0].name, AttributeName::Doc);
}

#[test]
fn moduledoc_is_recognised() {
    let src = r#"@moduledoc "hello""#;
    let attrs = extract_docs(src);
    assert_eq!(attrs.attributes.len(), 1);
    assert_eq!(attrs.attributes[0].name, AttributeName::Moduledoc);
}

#[test]
fn typedoc_is_recognised() {
    let src = r#"@typedoc "hello""#;
    let attrs = extract_docs(src);
    assert_eq!(attrs.attributes.len(), 1);
    assert_eq!(attrs.attributes[0].name, AttributeName::Typedoc);
}

#[test]
fn spec_is_recognised() {
    let src = "@spec foo(integer()) :: integer()";
    let attrs = extract_docs(src);
    assert_eq!(attrs.attributes.len(), 1);
    assert_eq!(attrs.attributes[0].name, AttributeName::Spec);
}

// ---------------------------------------------------------------------------
// Non-recognised names
// ---------------------------------------------------------------------------

#[test]
fn behaviour_is_not_recognised() {
    let src = "@behaviour GenServer";
    let attrs = extract_docs(src);
    assert!(
        attrs.attributes.is_empty(),
        "@behaviour must not be surfaced; got: {:?}",
        attrs.attributes
    );
}

#[test]
fn callback_is_not_recognised() {
    let src = "@callback foo() :: :ok";
    let attrs = extract_docs(src);
    assert!(
        attrs.attributes.is_empty(),
        "@callback must not be surfaced"
    );
}

#[test]
fn type_is_not_recognised() {
    let src = "@type my_type :: integer()";
    let attrs = extract_docs(src);
    assert!(attrs.attributes.is_empty(), "@type must not be surfaced");
}

#[test]
fn derive_is_not_recognised() {
    let src = "@derive [Jason.Encoder]";
    let attrs = extract_docs(src);
    assert!(attrs.attributes.is_empty(), "@derive must not be surfaced");
}

#[test]
fn empty_source_yields_no_attributes() {
    let attrs = extract_docs("");
    assert!(attrs.attributes.is_empty());
}

#[test]
fn source_with_no_attributes_yields_empty() {
    let src = "defmodule Foo do\n  def bar(), do: :ok\nend\n";
    let attrs = extract_docs(src);
    assert!(attrs.attributes.is_empty());
}

#[test]
fn source_with_only_unrecognised_attributes_yields_empty() {
    let src = "@behaviour GenServer\n@callback foo() :: :ok\n@type t :: atom()";
    let attrs = extract_docs(src);
    assert!(
        attrs.attributes.is_empty(),
        "only unrecognised attributes; got: {:?}",
        attrs.attributes
    );
}

// ---------------------------------------------------------------------------
// as_str
// ---------------------------------------------------------------------------

#[test]
fn attribute_name_as_str_doc() {
    assert_eq!(AttributeName::Doc.as_str(), "doc");
}

#[test]
fn attribute_name_as_str_moduledoc() {
    assert_eq!(AttributeName::Moduledoc.as_str(), "moduledoc");
}

#[test]
fn attribute_name_as_str_typedoc() {
    assert_eq!(AttributeName::Typedoc.as_str(), "typedoc");
}

#[test]
fn attribute_name_as_str_spec() {
    assert_eq!(AttributeName::Spec.as_str(), "spec");
}

// ---------------------------------------------------------------------------
// probe()
// ---------------------------------------------------------------------------

#[test]
fn probe_returns_true_for_doc() {
    assert!(probe(r#"@doc "hello""#));
}

#[test]
fn probe_returns_true_for_moduledoc() {
    assert!(probe(r#"@moduledoc "hello""#));
}

#[test]
fn probe_returns_true_for_spec() {
    assert!(probe("@spec foo() :: :ok"));
}

#[test]
fn probe_returns_false_for_empty() {
    assert!(!probe(""));
}

#[test]
fn probe_returns_false_for_unrecognised_only() {
    assert!(!probe("@behaviour GenServer\n@type t :: atom()"));
}

#[test]
fn probe_returns_true_when_recognised_among_unrecognised() {
    assert!(probe("@behaviour GenServer\n@doc \"hello\""));
}

#[test]
fn probe_rejects_candidate_spellings_in_comments_and_strings() {
    assert!(!probe("# @doc \"comment\"\nvalue = :ok"));
    assert!(!probe(r#"value = "@moduledoc in a string""#));
}

#[test]
fn non_attribute_unary_calls_are_rejected_by_probe_and_extract() {
    for src in [
        r#"!doc("hello")"#,
        r#"not doc("hello")"#,
        r#"-spec("hello")"#,
        r#"&moduledoc("hello")"#,
        r#"~~~typedoc("hello")"#,
        "@other 1\n!doc(\"hello\")",
        "@other 1\nnot doc(\"hello\")",
    ] {
        assert!(!probe(src), "probe must reject non-attribute unary: {src}");
        let attrs = extract_docs(src);
        assert!(
            attrs.attributes.is_empty(),
            "extract_docs must reject non-attribute unary {src}: got {:?}",
            attrs.attributes
        );
    }
}

#[test]
fn empty_argument_attribute_calls_are_rejected_by_probe_and_extract() {
    for src in [
        "@doc()",
        "@moduledoc()",
        "@typedoc()",
        "@spec()",
        "@doc(\n  # only a comment\n)",
    ] {
        assert!(!probe(src), "probe must reject empty call: {src}");
        let attrs = extract_docs(src);
        assert!(
            attrs.attributes.is_empty(),
            "extract_docs must reject empty call {src}: got {:?}",
            attrs.attributes
        );
    }
}

#[test]
fn leading_comment_in_arguments_is_skipped() {
    let src = "@doc(\n  # comment before body\n  \"real body\"\n)";
    let attrs = extract_docs(src);
    assert_eq!(attrs.attributes.len(), 1);
    assert_eq!(attrs.attributes[0].name, AttributeName::Doc);
    assert_eq!(
        attrs.attributes[0].body,
        erly_source::exdoc::AttributeBody::String("real body".to_owned())
    );

    let spec_src = "@spec(\n  # comment before signature\n  foo() :: :ok\n)";
    let spec_attrs = extract_docs(spec_src);
    assert_eq!(spec_attrs.attributes.len(), 1);
    assert_eq!(spec_attrs.attributes[0].name, AttributeName::Spec);
    assert_eq!(
        spec_attrs.attributes[0].body,
        erly_source::exdoc::AttributeBody::Other("foo() :: :ok".to_owned())
    );
}
