//! Error type for `rizer-elixir-spec`.

use thiserror::Error;

// Plain `use` for the variant field type; the consumer-facing re-export
// (`rizer_elixir_spec::TermDescription`) lives once in lib.rs.
use rizer_etf::TermDescription;

/// Error returned by [`crate::parse`].
///
/// Fail-loud: every unparseable or unexpected form surfaces as a typed
/// error. No `any()`/`nil` fabrication. Consumers decide recovery.
#[derive(Debug, Error)]
pub enum ElixirSpecError {
    /// A spec, type, or callback body `Term` did not parse as a valid
    /// typespec form via `rizer-erl-ast`.
    ///
    /// - `kind` names the declaration being parsed (`"spec"`,
    ///   `"type"`, `"typep"`, `"opaque"`, `"callback"`,
    ///   `"macrocallback"`).
    /// - `source` carries the typed parse error from `rizer-erl-ast`.
    #[error("{kind} body parse failed: {source}")]
    ParseFailed {
        /// Which kind of declaration failed (`"spec"`, `"type"`, ...).
        kind: &'static str,
        /// Underlying parse error.
        #[source]
        source: rizer_erl_ast::ParseError,
    },

    /// A shape `rizer-erl-ast` accepted but Elixir-specific assembly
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
