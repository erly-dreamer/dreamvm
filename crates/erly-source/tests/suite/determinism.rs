//! Determinism property: parsing the same source twice produces equal `green`
//! trees, equal `kind_strings`, and equal `errors`. The `tree_sitter::Tree`
//! field is `!PartialEq` and excluded from the comparison.

use erly_source::{Language, parse};

fn deterministic(language: Language, source: &str) {
    let a = parse(language, source);
    let b = parse(language, source);

    assert_eq!(
        a.green, b.green,
        "green trees differ across two parses of the same source ({:?})",
        language
    );
    assert_eq!(
        a.kind_strings, b.kind_strings,
        "kind_strings differ across two parses of the same source ({:?})",
        language
    );
    assert_eq!(
        a.errors, b.errors,
        "errors differ across two parses of the same source ({:?})",
        language
    );
}

// --- Erlang ---

#[cfg(feature = "erlang")]
#[test]
fn erlang_hello_deterministic() {
    deterministic(
        Language::Erlang,
        include_str!("../fixtures/erlang/hello.erl"),
    );
}

#[cfg(feature = "erlang")]
#[test]
fn erlang_arith_deterministic() {
    deterministic(
        Language::Erlang,
        include_str!("../fixtures/erlang/arith.erl"),
    );
}

#[cfg(feature = "erlang")]
#[test]
fn erlang_case_expr_deterministic() {
    deterministic(
        Language::Erlang,
        include_str!("../fixtures/erlang/case_expr.erl"),
    );
}

// --- Elixir ---

#[cfg(feature = "elixir")]
#[test]
fn elixir_hello_deterministic() {
    deterministic(
        Language::Elixir,
        include_str!("../fixtures/elixir/hello.ex"),
    );
}

#[cfg(feature = "elixir")]
#[test]
fn elixir_pipe_deterministic() {
    deterministic(Language::Elixir, include_str!("../fixtures/elixir/pipe.ex"));
}

#[cfg(feature = "elixir")]
#[test]
fn elixir_case_expr_deterministic() {
    deterministic(
        Language::Elixir,
        include_str!("../fixtures/elixir/case_expr.ex"),
    );
}

// --- Gleam ---

#[cfg(feature = "gleam")]
#[test]
fn gleam_hello_deterministic() {
    deterministic(
        Language::Gleam,
        include_str!("../fixtures/gleam/hello.gleam"),
    );
}

#[cfg(feature = "gleam")]
#[test]
fn gleam_option_deterministic() {
    deterministic(
        Language::Gleam,
        include_str!("../fixtures/gleam/option.gleam"),
    );
}

#[cfg(feature = "gleam")]
#[test]
fn gleam_result_deterministic() {
    deterministic(
        Language::Gleam,
        include_str!("../fixtures/gleam/result.gleam"),
    );
}
