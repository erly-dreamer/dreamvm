//! Error type for the instrument parser.

/// Errors surfaced by the instrument parser.
#[derive(Debug, thiserror::Error)]
pub enum InstrumentError {
    /// ETF decode failed.
    #[error("ETF decode failed: {0}")]
    Etf(#[from] erly_etf::DecodeError),

    /// Top-level shape did not match the documented
    /// `{ok, ...}` envelope or one of the inner shapes.
    #[error("invalid instrument shape: {detail}")]
    InvalidShape {
        /// Human-readable description of the shape mismatch.
        detail: String,
    },

    /// `instrument:allocations` / `instrument:carriers` returned
    /// `{error, not_enabled}`. OTP returns this tag from those
    /// functions whenever their scan gathers zero messages: the
    /// requested allocator types were not enabled when the scan ran,
    /// or the request's allocator/scheduler selection matched nothing
    /// (`lib/runtime_tools/src/instrument.erl`, `alloc_hist_receive/4`
    /// and `carrier_info_receive/3` both fail on a zero message count).
    /// Enabling the allocator types and retrying helps only in the
    /// first case; a selection that matches nothing fails again.
    #[error("instrument BIF returned {{error, not_enabled}}")]
    NotEnabled,

    /// A field that should have been a non-negative integer
    /// fitting the destination type was missing, negative, or out
    /// of range.
    #[error("invalid integer in {field}: {detail}")]
    InvalidInteger {
        /// Symbolic field name (e.g. `"histogram_start"`,
        /// `"bucket"`).
        field: &'static str,
        /// Description of the value that failed the conversion.
        detail: String,
    },

    /// An origin tuple did not match the documented
    /// `mfa() | pid() | port()` shapes.
    #[error("invalid allocation origin: {detail}")]
    InvalidOrigin {
        /// Description of the offending origin term.
        detail: String,
    },
}
