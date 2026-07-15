//! Error type for the Elixir Dbgi decoder.
//!
//! Malformed metadata surfaces as typed [`DbgiError`] values rather than
//! panics. Unknown shapes carry a [`TermDescription`] for diagnostics
//! without dumping the full term.

use std::fmt;

use erly_symbols::Atom;

// Re-export canonical TermDescription so consumers need not depend on
// erly-etf directly for error introspection. The canonical type lives in
// erly-etf; we do NOT define a local copy (AGENTS.md pitfall).
pub use erly_etf::TermDescription;

use erly_etf::Term;

/// Errors returned by [`crate::parse_module`] and [`crate::probe`].
///
/// Every malformed metadata path surfaces here as a typed variant.
#[derive(Debug)]
pub enum DbgiError {
    /// The debug-info version atom is not `:elixir_v1`. Forward-compatible:
    /// callers that need the raw payload for newer versions can inspect it.
    UnknownVersion {
        /// The version atom that was found.
        version: Atom,
        /// The raw metadata term (the `Map` component of `{Version, Map, Specs}`).
        ///
        /// Boxed so a large metadata payload does not inflate the error value,
        /// while still preserving the full payload for forward-compatible
        /// inspection.
        raw: Box<Term>,
    },

    /// A term at a specific position did not match the expected shape.
    UnexpectedShape {
        /// Human-readable description of where in the decode the mismatch occurred.
        reason: &'static str,
        /// Description of the actual term seen. The full term is not carried so
        /// a large input does not inflate the error.
        payload: TermDescription,
    },

    /// A required key was absent from a map term.
    MissingKey {
        /// The atom key name that was absent.
        key: &'static str,
    },

    /// A binary (or charlist codepoint sequence) at a specific position was
    /// not valid UTF-8. The original conversion error is preserved.
    InvalidUtf8 {
        /// Human-readable description of where in the decode the failure occurred.
        context: &'static str,
        /// The underlying conversion error from `String::from_utf8`. Preserved
        /// for source-chain inspection; never stringified at the boundary.
        source: std::string::FromUtf8Error,
    },
}

impl fmt::Display for DbgiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DbgiError::UnknownVersion { version, .. } => {
                write!(f, "unknown Elixir Dbgi version: {version}")
            }
            DbgiError::UnexpectedShape { reason, payload } => {
                write!(f, "unexpected shape at {reason}: got {payload}")
            }
            DbgiError::MissingKey { key } => {
                write!(f, "required key `{key}` missing from metadata map")
            }
            DbgiError::InvalidUtf8 { context, source } => {
                write!(f, "invalid UTF-8 at {context}: {source}")
            }
        }
    }
}

impl std::error::Error for DbgiError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            DbgiError::InvalidUtf8 { source, .. } => Some(source),
            _ => None,
        }
    }
}
