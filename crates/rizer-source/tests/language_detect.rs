//! `Language::from_extension` and `Language::from_path` detection tests.
//!
//! Covers all documented extensions and a sample of unrecognised ones.

use rizer_source::Language;
use std::path::Path;

// --- from_extension: recognised extensions ---

#[test]
fn erl_is_erlang() {
    assert_eq!(Language::from_extension("erl"), Some(Language::Erlang));
}

#[test]
fn hrl_is_erlang() {
    assert_eq!(Language::from_extension("hrl"), Some(Language::Erlang));
}

#[test]
fn escript_is_erlang() {
    assert_eq!(Language::from_extension("escript"), Some(Language::Erlang));
}

#[test]
fn ex_is_elixir() {
    assert_eq!(Language::from_extension("ex"), Some(Language::Elixir));
}

#[test]
fn exs_is_elixir() {
    assert_eq!(Language::from_extension("exs"), Some(Language::Elixir));
}

#[test]
fn gleam_is_gleam() {
    assert_eq!(Language::from_extension("gleam"), Some(Language::Gleam));
}

// --- from_extension: unrecognised extensions ---

#[test]
fn txt_is_none() {
    assert_eq!(Language::from_extension("txt"), None);
}

#[test]
fn rs_is_none() {
    assert_eq!(Language::from_extension("rs"), None);
}

#[test]
fn beam_is_none() {
    // .beam is a compiled artefact, not source.
    assert_eq!(Language::from_extension("beam"), None);
}

#[test]
fn empty_ext_is_none() {
    assert_eq!(Language::from_extension(""), None);
}

// --- from_path ---

#[test]
fn path_erl_file() {
    assert_eq!(
        Language::from_path(Path::new("src/foo.erl")),
        Some(Language::Erlang)
    );
}

#[test]
fn path_hrl_file() {
    assert_eq!(
        Language::from_path(Path::new("include/defs.hrl")),
        Some(Language::Erlang)
    );
}

#[test]
fn path_escript_file() {
    assert_eq!(
        Language::from_path(Path::new("scripts/run.escript")),
        Some(Language::Erlang)
    );
}

#[test]
fn path_ex_file() {
    assert_eq!(
        Language::from_path(Path::new("lib/hello.ex")),
        Some(Language::Elixir)
    );
}

#[test]
fn path_exs_file() {
    assert_eq!(
        Language::from_path(Path::new("test/helper.exs")),
        Some(Language::Elixir)
    );
}

#[test]
fn path_gleam_file() {
    assert_eq!(
        Language::from_path(Path::new("src/hello.gleam")),
        Some(Language::Gleam)
    );
}

#[test]
fn path_no_extension() {
    assert_eq!(Language::from_path(Path::new("Makefile")), None);
}

#[test]
fn path_unknown_extension() {
    assert_eq!(Language::from_path(Path::new("data.json")), None);
}
