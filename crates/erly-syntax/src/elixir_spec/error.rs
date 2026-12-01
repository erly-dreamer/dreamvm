//! Error type for `erly_syntax::elixir_spec`.

use thiserror::Error;

// Plain `use` for the variant field type; the caller-facing re-export
// (`crate::elixir_spec::TermDescription`) lives once in lib.rs.
use erly_etf::TermDescription;

/// Error returned by [`crate::elixir_spec::parse`].
///
/// Fail-loud: every unparseable or unexpected form surfaces as a typed
/// error. No `any()`/`nil` fabrication. Callers decide recovery.
#[derive(Debug, Error)]
pub enum ElixirSpecError {
    /// A spec, type, or callback body `Term` did not parse as a valid
    /// typespec form via `erly_syntax::erl_ast`.
    ///
    /// - `kind` names the declaration being parsed (`"spec"`,
    ///   `"type"`, `"typep"`, `"opaque"`, `"callback"`,
    ///   `"macrocallback"`).
    /// - `source` carries the typed parse error from `erly_syntax::erl_ast`.
    #[error("{kind} body parse failed: {source}")]
    ParseFailed {
        /// Which kind of declaration failed (`"spec"`, `"type"`, ...).
        kind: &'static str,
        /// Underlying parse error.
        #[source]
        source: crate::erl_ast::ParseError,
    },

    /// A shape `erly_syntax::erl_ast` accepted but Elixir-specific assembly
    /// could not map: for example, a malformed spec `Exprs` list, a
    /// zero-clause spec, or a type arity overflow.
    ///
    /// - `reason` is a static diagnostic label.
    /// - `payload` is a structural description of the unexpected term.
    #[error("unexpected shape ({reason})")]
    UnexpectedShape {
        /// Static diagnostic label.
        reason: &'static str,
        /// Structural description of the term that failed.
        payload: TermDescription,
    },
}
