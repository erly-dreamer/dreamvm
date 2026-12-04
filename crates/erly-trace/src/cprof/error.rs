//! Error type for the cprof parser.

/// All errors this crate can produce.
///
/// Each variant maps to a distinct failure mode in the ETF-term to
/// typed-struct pipeline. All variants implement `PartialEq` and `Eq`
/// so tests can assert specific error values without pattern matching
/// on strings.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CprofError {
    /// ETF decode failed. The bytes were not valid ETF or the 131
    /// version prefix was missing.
    #[error("ETF decode failed: {0}")]
    Etf(#[source] erly_etf::DecodeError),

    /// The top-level term shape was not a recognised cprof `analyse`
    /// return. Covers wrong tuple arity, unexpected variant types, and
    /// non-list where a list was required.
    #[error("invalid cprof analyse shape: {detail}")]
    InvalidShape {
        /// Human-readable description of what was expected vs. found.
        detail: String,
    },

    /// A field that should have been a non-negative integer was out of
    /// range or carried the wrong term shape.
    #[error("invalid call count in `{field}`: {detail}")]
    InvalidCount {
        /// Name of the field that was malformed (e.g. `total_call_count`,
        /// `mod_call_count`, `func_call_count`).
        field: &'static str,
        /// Human-readable description of the problem.
        detail: String,
    },

    /// An MFA tuple did not have the expected
    /// `{atom, atom, non_neg_integer}` shape.
    #[error("invalid MFA: {detail}")]
    InvalidMfa {
        /// Human-readable description of the problem.
        detail: String,
    },
}
