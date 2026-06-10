//! Error type for the Elixir Dbgi decoder.
//!
//! Per the resilience discipline: malformed metadata surfaces typed errors
//! (`DbgiError`), not panics. Unknown shapes carry a `TermDescription` for
//! diagnostic without dumping the full term. The silent-Nil substitution
//! pattern (anti-pattern from prior-art analysers) is explicitly rejected
//! (documented in `docs/by-design.md`).

use std::fmt;

use erly_symbols::Atom;

// Re-export canonical TermDescription so consumers need not depend on
// erly-etf directly for error introspection. The canonical type lives in
// erly-etf; we do NOT define a local copy (CLAUDE.md pitfall).
pub use erly_etf::TermDescription;

use erly_etf::Term;

/// Errors returned by [`crate::parse_module`] and [`crate::probe`].
///
/// Every malformed metadata path surfaces here as a typed variant. No panic
/// on user-supplied input at any format boundary.
#[derive(Debug)]
pub enum DbgiError {
    /// The debug-info version atom is not `:elixir_v1`. Forward-compatible:
    /// callers that need the raw payload for newer versions can inspect it.
    UnknownVersion {
        /// The version atom that was found.
        version: Atom,
        /// The raw metadata term (the `Map` component of `{Version, Map, Specs}`).
        ///
        /// Boxed to keep `DbgiError` below the `result_large_err` threshold while
        /// preserving the full payload for consumer inspection on forward-incompatible
        /// versions (scope-doc behavioural guarantee 2).
        raw: Box<Term>,
    },

    /// A term at a specific position did not match the expected shape.
    UnexpectedShape {
        /// Human-readable description of where in the decode the mismatch occurred.
        reason: &'static str,
        /// Description of the actual term seen (never the full term -- that could
        /// be large and would break the "no debug-dump in errors" discipline).
        payload: TermDescription,
    },

    /// A required key was absent from a map term.
    MissingKey {
        /// The atom key name that was absent.
        key: &'static str,
    },

    /// A binary (or charlist codepoint sequence) at a specific position was
    /// not valid UTF-8.
    ///
    /// Per the resilience discipline (`docs/stewardship/resilience.md`):
    /// malformed input surfaces as a typed error with the source preserved,
    /// not as a silently-fabricated empty string or `None`.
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
