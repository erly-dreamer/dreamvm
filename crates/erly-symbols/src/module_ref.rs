//! Cross-language module references and their conversions.
//!
//! ## Invariants
//!
//! - `ModuleRef::Elixir` parts **always start with `"Elixir"`** (the literal
//!   string, not a prefix). `["Elixir", "Foo", "Bar"]` is the canonical form;
//!   bare-alias inputs like `["Foo", "Bar"]` are normalised to the prefixed form
//!   at construction. This matches the Elixir compiler's atom-emission contract:
//!   every Elixir module atom on the BEAM is `Elixir.Foo.Bar`, never `Foo.Bar`.
//!
//! - `ModuleRef::Gleam` parts are joined by `@` to produce the BEAM atom
//!   (`["mod", "sub"]` -> `mod@sub`). Single-segment Gleam modules like
//!   `gleam_stdlib` round-trip through encode but the atom->parts decode returns
//!   `None`; callers that already know the language carry the bare name.
//!
//! ## Elixir double-prefix behaviour
//!
//! `["Elixir", "Foo"]` is already prefixed and normalises to itself. The input
//! `["Elixir", "Elixir", "Foo"]` is treated as specifying the valid (if unusual)
//! Elixir module `Elixir.Elixir.Foo`. It is not double-prefix protection that
//! strips the first `"Elixir"` -- a caller supplying two `"Elixir"` entries
//! means exactly that module. This choice avoids ambiguity: normalisation only
//! adds the prefix when it is absent, never strips a caller-supplied one.

use std::sync::Arc;

use crate::{Atom, AtomError};

/// Sealed parts list for `ModuleRef::Elixir` and `ModuleRef::Gleam` variants.
///
/// The field is private to this module so direct variant construction
/// (e.g. `ModuleRef::Elixir(ElixirParts(...))`) is not possible from outside;
/// callers must use `ModuleRef::elixir(...)` or `ModuleRef::gleam(...)`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ModuleParts(Vec<Arc<str>>);

impl ModuleParts {
    fn new(parts: Vec<Arc<str>>) -> Self {
        Self(parts)
    }

    /// The parts as a slice.
    pub fn as_slice(&self) -> &[Arc<str>] {
        &self.0
    }
}

/// A module reference keyed by source language, carrying enough
/// to reconstruct the canonical BEAM atom form on demand.
///
/// See the module-level docs and the crate scope doc for invariants
/// and conversion rules.
///
/// ## Construction
///
/// Use the smart constructors; do not attempt to construct `Elixir` or
/// `Gleam` variants directly. The `ModuleParts` inner type is public for
/// pattern-matching, but its only constructor is private to this module,
/// so `ModuleRef::Elixir(ModuleParts(...))` will not compile from outside.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ModuleRef {
    /// Erlang module: the source name is the BEAM atom verbatim.
    Erlang(Atom),
    /// Elixir module: parts always start with the literal `"Elixir"`.
    ///
    /// The BEAM atom is `Elixir.Foo.Bar` for parts `["Elixir", "Foo", "Bar"]`.
    /// Use [`ModuleRef::elixir`] to construct from potentially bare-alias input;
    /// the constructor normalises to the prefixed form, making it impossible to
    /// hold an `Elixir` variant whose first part is not `"Elixir"`.
    Elixir(ModuleParts),
    /// Gleam module: parts joined by `@` in the BEAM atom.
    ///
    /// The atom is `mod@sub` for parts `["mod", "sub"]`.
    Gleam(ModuleParts),
}

impl ModuleRef {
    /// Construct a `ModuleRef::Erlang` from an owned [`Atom`].
    ///
    /// This is the owned-input counterpart to [`ModuleRef::from_atom`],
    /// which takes a reference and clones. Callers that already hold an
    /// owned `Atom` avoid an extra clone by using this constructor.
    pub fn new(name: Atom) -> Self {
        ModuleRef::Erlang(name)
    }

    /// Construct a `ModuleRef::Erlang` from a statically-known `&str`.
    ///
    /// Equivalent to `ModuleRef::Erlang(Atom::known(name))`. Panics if
    /// `name` exceeds OTP's 255-character atom cap (same contract as
    /// [`Atom::known`]).
    pub fn erlang(name: &str) -> Self {
        ModuleRef::Erlang(Atom::known(name))
    }

    /// Construct a `ModuleRef::Elixir` from a parts slice, normalising
    /// bare-alias inputs on the way in.
    ///
    /// - `["Foo", "Bar"]` -> `Elixir(["Elixir", "Foo", "Bar"])`
    /// - `["Elixir", "Foo", "Bar"]` -> `Elixir(["Elixir", "Foo", "Bar"])` (already prefixed)
    /// - `["Elixir", "Elixir", "Foo"]` -> `Elixir(["Elixir", "Elixir", "Foo"])` (valid unusual module)
    ///
    /// An empty slice produces `Elixir(["Elixir"])` -- the bare `Elixir` module.
    pub fn elixir(parts: &[&str]) -> Self {
        let normalised = normalise_elixir_parts(parts);
        Self::Elixir(ModuleParts::new(normalised))
    }

    /// Construct a `ModuleRef::Gleam` from a parts slice.
    pub fn gleam(parts: &[&str]) -> Self {
        Self::Gleam(ModuleParts::new(
            parts.iter().map(|&s| Arc::from(s)).collect(),
        ))
    }

    /// Classify a BEAM atom as the appropriate `ModuleRef` variant.
    ///
    /// The three-way classification:
    /// - Atoms with an `"Elixir."` prefix or the bare `"Elixir"` atom ->
    ///   `ModuleRef::Elixir` (parts always start with `"Elixir"`).
    /// - Atoms containing `@` -> `ModuleRef::Gleam`.
    /// - Everything else -> `ModuleRef::Erlang`.
    ///
    /// This is the canonical entry point for converting a known-atom into a
    /// `ModuleRef` without manually inspecting prefixes or calling the decode
    /// helpers directly.
    pub fn from_atom(atom: &Atom) -> Self {
        let s = atom.as_str();
        if s == "Elixir" || s.starts_with("Elixir.") {
            // Atom already passes the 255-char cap; splitting on '.' and
            // collecting cannot exceed that cap.
            let parts: Vec<&str> = s.split('.').collect();
            let arced: Vec<Arc<str>> = parts.iter().map(|&p| Arc::from(p)).collect();
            return Self::Elixir(ModuleParts::new(arced));
        }
        if s.contains('@') {
            let arced: Vec<Arc<str>> = s.split('@').map(Arc::from).collect();
            return Self::Gleam(ModuleParts::new(arced));
        }
        Self::Erlang(atom.clone())
    }

    /// The parts of an `Elixir` or `Gleam` variant, or `None` for `Erlang`.
    ///
    /// For `Elixir`, the returned slice always starts with `"Elixir"`.
    /// For `Gleam`, the returned slice contains the raw segment strings.
    pub fn parts(&self) -> Option<&[Arc<str>]> {
        match self {
            Self::Erlang(_) => None,
            Self::Elixir(p) | Self::Gleam(p) => Some(p.as_slice()),
        }
    }

    /// Reconstruct the canonical BEAM atom for this module reference.
    ///
    /// Returns `Err(AtomError::TooLong)` if the resulting atom string would
    /// exceed OTP's 255-character cap (rare in practice but possible with very
    /// long Gleam paths or deeply nested Elixir modules).
    pub fn to_atom(&self) -> Result<Atom, AtomError> {
        match self {
            Self::Erlang(atom) => Ok(atom.clone()),
            Self::Elixir(parts) => elixir_module_to_erlang_atom(
                &parts
                    .as_slice()
                    .iter()
                    .map(|s| s.as_ref())
                    .collect::<Vec<_>>(),
            ),
            Self::Gleam(parts) => gleam_module_to_erlang_atom(
                &parts
                    .as_slice()
                    .iter()
                    .map(|s| s.as_ref())
                    .collect::<Vec<_>>(),
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// Internal normalisation helper
// ---------------------------------------------------------------------------

/// Normalise Elixir parts to always start with `"Elixir"`.
///
/// If the first element is already `"Elixir"`, the slice is used as-is.
/// Otherwise `"Elixir"` is prepended. An empty slice becomes `["Elixir"]`.
fn normalise_elixir_parts(parts: &[&str]) -> Vec<Arc<str>> {
    if parts.first().copied() == Some("Elixir") {
        parts.iter().map(|&s| Arc::from(s)).collect()
    } else {
        let mut result = Vec::with_capacity(parts.len() + 1);
        result.push(Arc::from("Elixir"));
        result.extend(parts.iter().map(|&s| Arc::from(s)));
        result
    }
}

// ---------------------------------------------------------------------------
// Public conversion functions
// ---------------------------------------------------------------------------

/// Encode Elixir module parts as the canonical BEAM atom (`Elixir.Foo.Bar`).
///
/// Input parts may include or omit the implicit `"Elixir"` prefix; both are
/// normalised to the same output. `["Foo", "Bar"]` and `["Elixir", "Foo", "Bar"]`
/// both produce the atom `Elixir.Foo.Bar`.
///
/// The `"Elixir"` token in the resulting atom is the literal compiler-emitted
/// prefix, not a separate part. The canonical join character is `.`.
///
/// Returns `Err(AtomError::TooLong)` if the joined string exceeds OTP's
/// 255-character cap.
pub fn elixir_module_to_erlang_atom(parts: &[&str]) -> Result<Atom, AtomError> {
    let normalised: Vec<&str> = if parts.first().copied() == Some("Elixir") {
        parts.to_vec()
    } else {
        let mut v = Vec::with_capacity(parts.len() + 1);
        v.push("Elixir");
        v.extend_from_slice(parts);
        v
    };
    let joined = normalised.join(".");
    joined.parse::<Atom>()
}

/// Decode a BEAM atom into Elixir module parts.
///
/// Returns `Some(["Elixir", "Foo", "Bar"])` for the atom `Elixir.Foo.Bar`.
/// Returns `Some(["Elixir"])` for the bare atom `"Elixir"` (the empty-parts
/// module; see `ModuleRef::elixir(&[])` which normalises to this form).
/// Returns `None` for any other atom.
///
/// The returned vec always starts with `"Elixir"` when `Some`, consistent with
/// the `ModuleRef::Elixir` invariant.
pub fn erlang_atom_to_elixir_module(atom: &Atom) -> Option<Vec<String>> {
    let s = atom.as_str();
    if s == "Elixir" {
        return Some(vec!["Elixir".to_string()]);
    }
    if !s.starts_with("Elixir.") {
        return None;
    }
    Some(s.split('.').map(|p| p.to_string()).collect())
}

/// Encode Gleam module parts as the canonical BEAM atom (`mod@sub`).
///
/// Parts are joined by `@`. Single-segment input (`["mod"]`) is valid and
/// produces the atom `mod` (no `@`). The round-trip for single-segment
/// modules is one-way: [`erlang_atom_to_gleam_module`] returns `None` for
/// atoms without `@`.
///
/// Returns `Err(AtomError::TooLong)` if the joined string exceeds OTP's
/// 255-character cap.
pub fn gleam_module_to_erlang_atom(parts: &[&str]) -> Result<Atom, AtomError> {
    let joined = parts.join("@");
    joined.parse::<Atom>()
}

/// Decode a BEAM atom into Gleam module parts.
///
/// Splits on `@`. Returns `None` for atoms containing no `@` separator
/// (e.g. `gleam_stdlib`, a single-segment Gleam module, or any plain Erlang
/// atom). Returns `Some(parts)` when at least one `@` is present.
pub fn erlang_atom_to_gleam_module(atom: &Atom) -> Option<Vec<String>> {
    let s = atom.as_str();
    if !s.contains('@') {
        return None;
    }
    Some(s.split('@').map(|p| p.to_string()).collect())
}
