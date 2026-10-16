//! Error type for ETF conversion and codec operations.

use thiserror::Error;

/// An error raised while converting between DREAM terms and the external
/// term format, or while decoding external-format bytes.
#[derive(Debug, Error)]
pub enum EtfError {
    /// A term shape cannot be represented in ETF.
    #[error("unsupported ETF term shape: {reason}")]
    UnsupportedTermShape {
        /// Human-readable description of the unsupported shape.
        reason: &'static str,
    },

    /// A selected immutable owner could not produce its sealed semantic value.
    #[doc(hidden)]
    #[error("owned term projection failed: {reason}")]
    OwnedTermProjection {
        /// Closed lower-boundary failure classification.
        reason: &'static str,
    },

    /// The external-format bytes were malformed or truncated.
    ///
    /// Wraps `erly_etf::DecodeError`. `binary_to_term` maps this to `badarg`,
    /// matching OTP (`binary_to_term/1` on bad bytes raises `badarg`).
    /// OTP source: `erts/emulator/beam/external.c` `binary_to_term_1`.
    #[error("malformed external-format bytes: {0}")]
    Decode(#[from] erly_etf::DecodeError),

    /// A source-erased identity exactly matched this VM but could not be
    /// represented as an OTP internal identity.
    #[doc(hidden)]
    #[error("invalid exact-current identity: {0}")]
    IdentityClassification(#[from] dreamvm_term::IdentityClassificationError),

    /// A payload-bearing reference could not publish its weak same-VM
    /// recovery association before serialization.
    #[doc(hidden)]
    #[error("could not save magic-reference payload: {0}")]
    MagicReferenceSave(#[from] dreamvm_term::MagicReferenceSaveError),

    /// `LOCAL_EXT` was requested or observed without the exact owning VM.
    #[error("LOCAL_EXT requires the exact VM identity domain")]
    LocalExtRequiresVm,

    /// A `LOCAL_EXT` wrapper was produced by another VM or was corrupted.
    #[error("LOCAL_EXT block hash does not match this VM")]
    LocalExtHashMismatch,

    /// Local encoding encountered an Internal identity from another or
    /// terminal VM domain.
    #[error("LOCAL_EXT cannot encode an Internal identity owned by another or terminal VM")]
    ForeignVmLocalIdentity,

    /// A VM-local identity carried invalid numeric fields or was decoded after
    /// the domain became terminal.
    #[error("invalid VM-local identity in LOCAL_EXT: {0}")]
    LocalIdentity(#[from] dreamvm_term::VmIdentityError),

    /// A legacy `REFERENCE_EXT` or `NEW_REFERENCE_EXT` carried a first id word
    /// wider than OTP's 18-bit legacy field.
    ///
    /// This is tag-specific validation: `NEWER_REFERENCE_EXT` admits the wider
    /// external representation and VM-bound classification applies the
    /// internal bound only to an exact-current value.
    #[error("legacy ETF reference first word exceeds OTP's 18-bit field")]
    LegacyReferenceNumberOutOfRange,

    /// The term nesting depth exceeded the configured limit.
    #[error("binary_to_term: term depth {depth} exceeds max_depth {max}")]
    DepthLimitExceeded {
        /// The depth at which decoding was aborted.
        depth: u32,
        /// The configured limit.
        max: u32,
    },

    /// The input or declared inflated size exceeded the configured limit.
    #[error("binary_to_term: payload size {size} bytes exceeds max_size_bytes {max}")]
    SizeLimitExceeded {
        /// Observed input or declared inflated size.
        size: usize,
        /// The configured limit.
        max: usize,
    },
}
