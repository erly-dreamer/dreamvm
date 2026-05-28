//! Error type for ETF conversion and codec operations.

use thiserror::Error;

/// An error raised while converting between DREAM terms and the external
/// term format, or while decoding external-format bytes.
#[derive(Debug, Error)]
pub enum EtfError {
    /// A term shape has no analogue in the target representation.
    ///
    /// Raised both when converting an `erly_etf::Term` that DREAM does not
    /// consume (e.g. `NativeRecord`) and when serialising a DREAM `Term` that
    /// is not ETF-serialisable (e.g. `Fun`, `Resource`).
    #[error("unsupported ETF term shape: {reason}")]
    UnsupportedTermShape {
        /// Human-readable description of the unsupported shape.
        reason: &'static str,
    },

    /// The external-format bytes were malformed or truncated.
    ///
    /// Wraps `erly_etf::DecodeError`. `binary_to_term` maps this to `badarg`,
    /// matching OTP (`binary_to_term/1` on bad bytes raises `badarg`).
    /// OTP source: `erts/emulator/beam/external.c` `binary_to_term_1`.
    #[error("malformed external-format bytes: {0}")]
    Decode(#[from] erly_etf::DecodeError),
}
