//! Round-trip property: `SyntaxNode::text().to_string() == source` for every
//! fixture. The rowan green tree must be lossless.

use erly_source::{Language, SyntaxNode, parse};

fn roundtrip(language: Language, source: &str) {
    let parsed = parse(language, source);
    let root = SyntaxNode::new_root(parsed.green.clone());
    let reconstructed = root.text().to_string();
    assert_eq!(
        reconstructed, source,
        "round-trip failed for {:?}: reconstructed source does not match input",
        language
    );
}

// --- Erlang ---

#[cfg(feature = "erlang")]
#[test]
fn erlang_hello_roundtrip() {
    roundtrip(
        Language::Erlang,
        include_str!("../fixtures/erlang/hello.erl"),
    );
}

#[cfg(feature = "erlang")]
#[test]
fn erlang_arith_roundtrip() {
    roundtrip(
        Language::Erlang,
        include_str!("../fixtures/erlang/arith.erl"),
    );
}

#[cfg(feature = "erlang")]
#[test]
fn erlang_case_expr_roundtrip() {
    roundtrip(
        Language::Erlang,
        include_str!("../fixtures/erlang/case_expr.erl"),
    );
}

// --- Elixir ---

#[cfg(feature = "elixir")]
#[test]
fn elixir_hello_roundtrip() {
    roundtrip(
        Language::Elixir,
        include_str!("../fixtures/elixir/hello.ex"),
    );
}

#[cfg(feature = "elixir")]
#[test]
fn elixir_pipe_roundtrip() {
    roundtrip(Language::Elixir, include_str!("../fixtures/elixir/pipe.ex"));
}

#[cfg(feature = "elixir")]
#[test]
fn elixir_case_expr_roundtrip() {
    roundtrip(
        Language::Elixir,
        include_str!("../fixtures/elixir/case_expr.ex"),
    );
}

// --- Gleam ---

#[cfg(feature = "gleam")]
#[test]
fn gleam_hello_roundtrip() {
    roundtrip(
        Language::Gleam,
        include_str!("../fixtures/gleam/hello.gleam"),
    );
}

#[cfg(feature = "gleam")]
#[test]
fn gleam_option_roundtrip() {
    roundtrip(
        Language::Gleam,
        include_str!("../fixtures/gleam/option.gleam"),
    );
}

#[cfg(feature = "gleam")]
#[test]
fn gleam_result_roundtrip() {
    roundtrip(
        Language::Gleam,
        include_str!("../fixtures/gleam/result.gleam"),
    );
}

// ---------------------------------------------------------------------------
// Broken-input round-trips
//
// Even when tree-sitter emits ERROR or MISSING nodes, the rowan green tree
// must still be lossless: `root.text().to_string() == source`.
// ---------------------------------------------------------------------------

/// Syntactically broken Erlang round-trips without loss.
///
/// The input is deliberately invalid: a module declaration with a
/// malformed attribute and a stray dot. Tree-sitter inserts ERROR / MISSING
/// nodes; the rowan tree must still reproduce the original source verbatim.
#[cfg(feature = "erlang")]
#[test]
fn erlang_broken_input_roundtrip() {
    let source = "-module(foo).\n-bad_attribute.\n.\n";
    roundtrip(Language::Erlang, source);
}

/// Syntactically broken Elixir round-trips without loss.
///
/// Unbalanced `do`/`end` with a stray operator forces ERROR nodes.
#[cfg(feature = "elixir")]
#[test]
fn elixir_broken_input_roundtrip() {
    let source = "defmodule Broken do\n  def foo do\n  end\n  @@invalid_attribute\nend\n";
    roundtrip(Language::Elixir, source);
}

/// Syntactically broken Gleam round-trips without loss.
///
/// Missing function body forces MISSING / ERROR nodes.
#[cfg(feature = "gleam")]
#[test]
fn gleam_broken_input_roundtrip() {
    let source = "pub fn broken(\n";
    roundtrip(Language::Gleam, source);
}
