//! Error type for the msacc parser.

/// Errors surfaced by the rizer-msacc parser.
#[derive(Debug, thiserror::Error)]
pub enum MsaccError {
    /// ETF decode failed.
    #[error("ETF decode failed: {0}")]
    Etf(#[from] rizer_etf::DecodeError),

    /// Top-level shape did not match either `msacc_data` or
    /// `msacc_stats` form.
    #[error("invalid msacc shape: {detail}")]
    InvalidShape {
        /// Human-readable description of the shape mismatch.
        detail: String,
    },

    /// A field that should have been a non-negative integer fitting
    /// the destination type was missing, negative, or out of range.
    #[error("invalid integer in {field}: {detail}")]
    InvalidInteger {
        /// Symbolic field name (e.g. `"thread.id"`, `"counter.us"`).
        field: &'static str,
        /// Description of the value that failed the conversion.
        detail: String,
    },

    /// A field that should have been a float was missing or carried
    /// the wrong term shape.
    #[error("invalid float in {field}: {detail}")]
    InvalidFloat {
        /// Symbolic field name.
        field: &'static str,
        /// Description of the value that failed the conversion.
        detail: String,
    },
}
