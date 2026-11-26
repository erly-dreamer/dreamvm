//! Error type for the msacc parser.

/// Errors surfaced by the msacc parser.
#[derive(Debug, thiserror::Error)]
pub enum MsaccError {
    /// ETF decode failed.
    #[error("ETF decode failed: {0}")]
    Etf(#[from] erly_etf::DecodeError),

    /// A shape did not match the msacc form: wrong container kind, a
    /// missing required key, an unknown atom, or mixed `msacc_data` /
    /// `msacc_stats` threads. Applies at the top level and to every
    /// nested thread map and counter map.
    #[error("invalid msacc shape: {detail}")]
    InvalidShape {
        /// Human-readable description of the shape mismatch.
        detail: String,
    },

    /// A supplied integer field failed conversion: the value is not
    /// an integer, is negative, or is out of range for the
    /// destination type. Missing required keys are
    /// [`MsaccError::InvalidShape`].
    #[error("invalid integer in {field}: {detail}")]
    InvalidInteger {
        /// Symbolic field name (e.g. `"thread.id"`, `"counter.us"`).
        field: &'static str,
        /// Description of the value that failed the conversion.
        detail: String,
    },

    /// A supplied float field carried the wrong term shape. Missing
    /// required keys are [`MsaccError::InvalidShape`].
    #[error("invalid float in {field}: {detail}")]
    InvalidFloat {
        /// Symbolic field name.
        field: &'static str,
        /// Description of the value that failed the conversion.
        detail: String,
    },
}
