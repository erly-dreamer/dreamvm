//! `Dialect` `FromStr` and `Display` round-trip tests.

use std::str::FromStr;

use erly_syntax::dialect::Dialect;

#[test]
fn erlang_round_trips() {
    let d = Dialect::from_str("erlang").unwrap();
    assert_eq!(d, Dialect::Erlang);
    assert_eq!(d.to_string(), "erlang");
}

#[test]
fn elixir_round_trips() {
    let d = Dialect::from_str("elixir").unwrap();
    assert_eq!(d, Dialect::Elixir);
    assert_eq!(d.to_string(), "elixir");
}

#[test]
fn gleam_round_trips() {
    let d = Dialect::from_str("gleam").unwrap();
    assert_eq!(d, Dialect::Gleam);
    assert_eq!(d.to_string(), "gleam");
}

#[test]
fn case_insensitive_erlang() {
    assert_eq!(Dialect::from_str("Erlang").unwrap(), Dialect::Erlang);
    assert_eq!(Dialect::from_str("ERLANG").unwrap(), Dialect::Erlang);
    assert_eq!(Dialect::from_str("ErLaNg").unwrap(), Dialect::Erlang);
}

#[test]
fn case_insensitive_elixir() {
    assert_eq!(Dialect::from_str("Elixir").unwrap(), Dialect::Elixir);
    assert_eq!(Dialect::from_str("ELIXIR").unwrap(), Dialect::Elixir);
}

#[test]
fn case_insensitive_gleam() {
    assert_eq!(Dialect::from_str("Gleam").unwrap(), Dialect::Gleam);
    assert_eq!(Dialect::from_str("GLEAM").unwrap(), Dialect::Gleam);
}

#[test]
fn unknown_dialect_returns_error() {
    let err = Dialect::from_str("haskell").unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("haskell"),
        "error message should mention the input: {msg}"
    );
    // The diagnostic names the supported choices.
    for choice in ["erlang", "elixir", "gleam"] {
        assert!(
            msg.contains(choice),
            "error message should list '{choice}' as supported: {msg}"
        );
    }
}

#[test]
fn empty_string_returns_error() {
    assert!(Dialect::from_str("").is_err());
}

#[test]
fn display_is_lowercase() {
    assert_eq!(Dialect::Erlang.to_string(), "erlang");
    assert_eq!(Dialect::Elixir.to_string(), "elixir");
    assert_eq!(Dialect::Gleam.to_string(), "gleam");
}
