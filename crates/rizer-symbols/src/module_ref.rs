//! Cross-language module references and their conversions.

use std::sync::Arc;

use crate::Atom;

/// A module reference keyed by source language, carrying enough
/// to reconstruct the canonical BEAM atom form on demand.
///
/// See the crate scope doc for the conversion rules.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ModuleRef {
    /// Erlang module: the source name is the BEAM atom verbatim.
    Erlang(Atom),
    /// Elixir module: parts always start with the literal
    /// `"Elixir"` (the BEAM atom is `Elixir.Foo.Bar` for parts
    /// `["Elixir", "Foo", "Bar"]`).
    Elixir(Vec<Arc<str>>),
    /// Gleam module: parts joined by `@` in the BEAM atom (the
    /// atom is `mod@sub` for parts `["mod", "sub"]`).
    Gleam(Vec<Arc<str>>),
}

/// Encode Elixir module parts as the canonical BEAM atom
/// (`Elixir.Foo.Bar`).
///
/// Whether the input parts are expected to include or exclude
/// the implicit `"Elixir"` prefix is decided in phase 1, item 4
/// alongside the rest of the conversion API. The choice must
/// align with [`ModuleRef::Elixir`]'s storage shape.
pub fn elixir_module_to_erlang_atom(_parts: &[&str]) -> Atom {
    todo!("phase 1, item 4")
}

/// Decode a BEAM atom into Elixir module parts. Returns `None`
/// when the atom does not start with the literal `"Elixir."`
/// prefix.
pub fn erlang_atom_to_elixir_module(_atom: &Atom) -> Option<Vec<String>> {
    todo!("phase 1, item 4")
}

/// Encode Gleam module parts as the canonical BEAM atom
/// (`mod@sub`).
pub fn gleam_module_to_erlang_atom(_parts: &[&str]) -> Atom {
    todo!("phase 1, item 4")
}

/// Decode a BEAM atom into Gleam module parts. Returns `None`
/// when the atom contains no `@` separator (e.g. a single-segment
/// Gleam module like `gleam_stdlib`).
pub fn erlang_atom_to_gleam_module(_atom: &Atom) -> Option<Vec<String>> {
    todo!("phase 1, item 4")
}
