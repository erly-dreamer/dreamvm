//! Real-fixture tests against committed `.ex` files.
//!
//! Fixtures live under `tests/fixtures/` and are committed to the repo.
//! They are maintained manually; `cargo xtask gen-exdoc-fixtures` reports this
//! and exits cleanly.
//!
//! Corpus:
//!   - `comprehensive_exdoc.ex`: hand-rolled fixture exercising all four
//!     attribute names, all three AttributeBody variants, heredoc indentation
//!     stripping, sigil fall-through, keyword-list bodies, nested defmodule
//!     scanning, and non-ASCII content. All attributes compile under the
//!     pinned Elixir toolchain (charlist-bodied doc attributes are
//!     compiler-rejected; that shape is covered by `tests/bodies.rs`).
//!   - `simple_exdoc.ex`: minimal happy-path fixture -- one of each recognised
//!     name, all in a single defmodule.

use erly_source::exdoc::{AttributeBody, AttributeName, extract_docs};

fn fixture(name: &str) -> String {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR")
        .expect("CARGO_MANIFEST_DIR must be set in test context");
    let path = std::path::Path::new(&manifest_dir)
        .join("tests/fixtures")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading fixture {name}: {e}"))
}

// ---------------------------------------------------------------------------
// comprehensive_exdoc.ex
// ---------------------------------------------------------------------------

#[test]
fn comprehensive_has_multiple_attributes() {
    let src = fixture("comprehensive_exdoc.ex");
    let attrs = extract_docs(&src);
    assert_eq!(
        attrs.attributes.len(),
        30,
        "expected exactly 30 attributes in comprehensive fixture; got {}",
        attrs.attributes.len()
    );
}

#[test]
fn comprehensive_has_doc_attributes() {
    let src = fixture("comprehensive_exdoc.ex");
    let attrs = extract_docs(&src);
    let count = attrs
        .attributes
        .iter()
        .filter(|a| a.name == AttributeName::Doc)
        .count();
    assert!(
        count >= 4,
        "expected at least 4 @doc attributes; got {count}"
    );
}

#[test]
fn comprehensive_has_moduledoc_attributes() {
    let src = fixture("comprehensive_exdoc.ex");
    let attrs = extract_docs(&src);
    let count = attrs
        .attributes
        .iter()
        .filter(|a| a.name == AttributeName::Moduledoc)
        .count();
    assert!(
        count >= 1,
        "expected at least 1 @moduledoc attribute; got {count}"
    );
}

#[test]
fn comprehensive_has_typedoc_attributes() {
    let src = fixture("comprehensive_exdoc.ex");
    let attrs = extract_docs(&src);
    let count = attrs
        .attributes
        .iter()
        .filter(|a| a.name == AttributeName::Typedoc)
        .count();
    assert!(
        count >= 2,
        "expected at least 2 @typedoc attributes; got {count}"
    );
}

#[test]
fn comprehensive_has_spec_attributes() {
    let src = fixture("comprehensive_exdoc.ex");
    let attrs = extract_docs(&src);
    let count = attrs
        .attributes
        .iter()
        .filter(|a| a.name == AttributeName::Spec)
        .count();
    assert!(
        count >= 4,
        "expected at least 4 @spec attributes; got {count}"
    );
}

#[test]
fn comprehensive_has_hidden_body() {
    let src = fixture("comprehensive_exdoc.ex");
    let attrs = extract_docs(&src);
    let hidden_count = attrs
        .attributes
        .iter()
        .filter(|a| a.body == AttributeBody::Hidden)
        .count();
    assert!(
        hidden_count >= 2,
        "expected at least 2 Hidden attributes; got {hidden_count}"
    );
}

#[test]
fn comprehensive_has_other_body() {
    let src = fixture("comprehensive_exdoc.ex");
    let attrs = extract_docs(&src);
    let other_count = attrs
        .attributes
        .iter()
        .filter(|a| matches!(&a.body, AttributeBody::Other(_)))
        .count();
    assert!(
        other_count >= 2,
        "expected at least 2 Other attributes (keyword list, sigils, spec sigs); got {other_count}"
    );
}

#[test]
fn comprehensive_has_string_body() {
    let src = fixture("comprehensive_exdoc.ex");
    let attrs = extract_docs(&src);
    let string_count = attrs
        .attributes
        .iter()
        .filter(|a| matches!(&a.body, AttributeBody::String(_)))
        .count();
    assert!(
        string_count >= 4,
        "expected at least 4 String body attributes; got {string_count}"
    );
}

#[test]
fn comprehensive_heredoc_moduledoc_stripped() {
    let src = fixture("comprehensive_exdoc.ex");
    let attrs = extract_docs(&src);
    // The first @moduledoc in the fixture is a heredoc. Its body should not
    // start with a newline (the leading '\n' after the opening `"""` is
    // stripped). It DOES end with '\n': Elixir heredoc bodies always include
    // the trailing newline before the closing `"""`. The indent-only spaces
    // after that last '\n' must not appear in the body.
    let moduledoc = attrs
        .attributes
        .iter()
        .find(|a| a.name == AttributeName::Moduledoc);
    assert!(moduledoc.is_some(), "expected a @moduledoc attribute");
    if let Some(attr) = moduledoc
        && let AttributeBody::String(body) = &attr.body
    {
        assert!(
            !body.starts_with('\n'),
            "heredoc body should not start with newline after stripping: {body:?}"
        );
        assert!(
            body.ends_with('\n'),
            "heredoc body should end with trailing newline (Elixir heredoc invariant): {body:?}"
        );
        // The indent spaces (2 spaces in the fixture) must not trail after '\n'.
        assert!(
            !body.ends_with("\n  "),
            "heredoc body must not retain closing-indent spaces: {body:?}"
        );
    }
}

#[test]
fn comprehensive_spot_check_single_line_doc() {
    let src = fixture("comprehensive_exdoc.ex");
    let attrs = extract_docs(&src);
    let has_single_line = attrs.attributes.iter().any(|a| {
        a.name == AttributeName::Doc
            && matches!(&a.body, AttributeBody::String(s) if s == "Single-line doc.")
    });
    assert!(
        has_single_line,
        "expected @doc \"Single-line doc.\" in fixture"
    );
}

#[test]
fn comprehensive_string_typedoc_recognised() {
    let src = fixture("comprehensive_exdoc.ex");
    let attrs = extract_docs(&src);
    let has_typedoc = attrs.attributes.iter().any(|a| {
        a.name == AttributeName::Typedoc
            && matches!(&a.body, AttributeBody::String(s) if s == "A simple integer alias.")
    });
    assert!(
        has_typedoc,
        "expected @typedoc \"A simple integer alias.\" to produce String body"
    );
}

#[test]
fn comprehensive_attributes_in_source_order() {
    let src = fixture("comprehensive_exdoc.ex");
    let attrs = extract_docs(&src);
    // Verify monotonically non-decreasing start_line.
    let mut prev = 0u32;
    for attr in &attrs.attributes {
        assert!(
            attr.start_line >= prev,
            "attributes out of order: start_line {} after {}",
            attr.start_line,
            prev
        );
        prev = attr.start_line;
    }
}

#[test]
fn comprehensive_nested_module_attributes_surfaced() {
    let src = fixture("comprehensive_exdoc.ex");
    let attrs = extract_docs(&src);
    // The fixture contains nested Inner and InnerTwo modules with attributes.
    // Confirm at least one @doc with body "Inner function doc." is present.
    let has_inner = attrs.attributes.iter().any(|a| {
        a.name == AttributeName::Doc
            && matches!(&a.body, AttributeBody::String(s) if s == "Inner function doc.")
    });
    assert!(
        has_inner,
        "expected nested Inner module @doc to be surfaced"
    );
}

// ---------------------------------------------------------------------------
// simple_exdoc.ex
// ---------------------------------------------------------------------------

#[test]
fn simple_has_all_four_names() {
    let src = fixture("simple_exdoc.ex");
    let attrs = extract_docs(&src);

    let has_doc = attrs
        .attributes
        .iter()
        .any(|a| a.name == AttributeName::Doc);
    let has_moduledoc = attrs
        .attributes
        .iter()
        .any(|a| a.name == AttributeName::Moduledoc);
    let has_typedoc = attrs
        .attributes
        .iter()
        .any(|a| a.name == AttributeName::Typedoc);
    let has_spec = attrs
        .attributes
        .iter()
        .any(|a| a.name == AttributeName::Spec);

    assert!(has_doc, "simple fixture must have @doc");
    assert!(has_moduledoc, "simple fixture must have @moduledoc");
    assert!(has_typedoc, "simple fixture must have @typedoc");
    assert!(has_spec, "simple fixture must have @spec");
}

#[test]
fn simple_moduledoc_is_string_body() {
    let src = fixture("simple_exdoc.ex");
    let attrs = extract_docs(&src);
    let moduledoc = attrs
        .attributes
        .iter()
        .find(|a| a.name == AttributeName::Moduledoc)
        .expect("expected @moduledoc in simple fixture");
    assert!(
        matches!(&moduledoc.body, AttributeBody::String(_)),
        "expected String body for @moduledoc; got {:?}",
        moduledoc.body
    );
}

#[test]
fn simple_doc_is_string_body() {
    let src = fixture("simple_exdoc.ex");
    let attrs = extract_docs(&src);
    let doc = attrs
        .attributes
        .iter()
        .find(|a| a.name == AttributeName::Doc)
        .expect("expected @doc in simple fixture");
    assert!(
        matches!(&doc.body, AttributeBody::String(_)),
        "expected String body for @doc; got {:?}",
        doc.body
    );
}

#[test]
fn simple_spec_is_other_body() {
    let src = fixture("simple_exdoc.ex");
    let attrs = extract_docs(&src);
    let spec = attrs
        .attributes
        .iter()
        .find(|a| a.name == AttributeName::Spec)
        .expect("expected @spec in simple fixture");
    assert!(
        matches!(&spec.body, AttributeBody::Other(_)),
        "expected Other body for @spec; got {:?}",
        spec.body
    );
}
