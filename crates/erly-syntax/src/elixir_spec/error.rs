//! Error type for `erly_syntax::elixir_spec`.

use std::fmt;

// Plain `use` for the variant field type; the caller-facing re-export
// (`crate::elixir_spec::TermDescription`) lives once in lib.rs.
use erly_etf::TermDescription;

/// Error returned by [`crate::elixir_spec::parse`].
///
/// Fail-loud: every unparseable or unexpected form surfaces as a typed
/// error. No `any()`/`nil` fabrication. Callers decide recovery.
#[derive(Debug)]
pub enum ElixirSpecError {
    /// A spec, type, or callback body `Term` did not parse as a valid
    /// typespec form via `erly_syntax::erl_ast`.
    ///
    /// - `kind` names the declaration being parsed (`"spec"`,
    ///   `"type"`, `"typep"`, `"opaque"`, `"callback"`,
    ///   `"macrocallback"`).
    /// - `declaration` is the declaration key, spelled `Name/Arity` as
    ///   the Dbgi metadata stores it.
    /// - `clause` is the zero-based position of the failing clause in
    ///   the declaration's function-type list; `None` when the failure
    ///   is not tied to one clause (a type body).
    /// - `source` carries the typed parse error from `erly_syntax::erl_ast`.
    ParseFailed {
        /// Which kind of declaration failed (`"spec"`, `"type"`, ...).
        kind: &'static str,
        /// Declaration key, spelled `Name/Arity`.
        declaration: String,
        /// Zero-based position of the failing clause, when the failure
        /// is tied to one.
        clause: Option<usize>,
        /// Underlying parse error. Boxed so the error stays small
        /// enough to return by value.
        source: Box<crate::erl_ast::ParseError>,
    },

    /// A decoded Dbgi term did not have the shape the adapter requires,
    /// checked before or beyond `erly_syntax::erl_ast` parsing: for
    /// example, a malformed spec `Exprs` list, a zero-clause spec, or an
    /// arity exceeding its bound (the OTP 255-argument bound for specs
    /// and callbacks, whose arities mirror function arities; the
    /// adapter's `TypeRef` arity bound for type declarations).
    ///
    /// - `reason` is a static diagnostic label.
    /// - `payload` is a structural description of the unexpected term.
    UnexpectedShape {
        /// Static diagnostic label.
        reason: &'static str,
        /// Structural description of the term that failed.
        payload: TermDescription,
    },
}

impl fmt::Display for ElixirSpecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ElixirSpecError::ParseFailed {
                kind,
                declaration,
                clause,
                source,
            } => {
                write!(f, "{kind} `{declaration}`")?;
                if let Some(position) = clause {
                    write!(f, " clause {position}")?;
                }
                write!(f, " parse failed: {}", **source)
            }
            ElixirSpecError::UnexpectedShape { reason, .. } => {
                write!(f, "unexpected shape ({reason})")
            }
        }
    }
}

impl std::error::Error for ElixirSpecError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ElixirSpecError::ParseFailed { source, .. } => Some(source),
            ElixirSpecError::UnexpectedShape { .. } => None,
        }
    }
}
