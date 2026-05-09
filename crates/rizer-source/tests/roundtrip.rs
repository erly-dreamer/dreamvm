//! Round-trip property: `SyntaxNode::text().to_string() == source` for every
//! fixture. The rowan green tree must be lossless.

use rizer_source::{Language, SyntaxNode, parse};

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

#[test]
fn erlang_hello_roundtrip() {
    roundtrip(Language::Erlang, include_str!("fixtures/erlang/hello.erl"));
}

#[test]
fn erlang_arith_roundtrip() {
    roundtrip(Language::Erlang, include_str!("fixtures/erlang/arith.erl"));
}

#[test]
fn erlang_case_expr_roundtrip() {
    roundtrip(
        Language::Erlang,
        include_str!("fixtures/erlang/case_expr.erl"),
    );
}

// --- Elixir ---

#[test]
fn elixir_hello_roundtrip() {
    roundtrip(Language::Elixir, include_str!("fixtures/elixir/hello.ex"));
}

#[test]
fn elixir_pipe_roundtrip() {
    roundtrip(Language::Elixir, include_str!("fixtures/elixir/pipe.ex"));
}

#[test]
fn elixir_case_expr_roundtrip() {
    roundtrip(
        Language::Elixir,
        include_str!("fixtures/elixir/case_expr.ex"),
    );
}

// --- Gleam ---

#[test]
fn gleam_hello_roundtrip() {
    roundtrip(Language::Gleam, include_str!("fixtures/gleam/hello.gleam"));
}

#[test]
fn gleam_option_roundtrip() {
    roundtrip(Language::Gleam, include_str!("fixtures/gleam/option.gleam"));
}

#[test]
fn gleam_result_roundtrip() {
    roundtrip(Language::Gleam, include_str!("fixtures/gleam/result.gleam"));
}
