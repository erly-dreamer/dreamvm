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

    /// The node atom table cap was exceeded while interning an atom during ETF
    /// conversion.
    ///
    /// Raised by the distribution-path `etf_to_dream` when
    /// `AtomTable::intern` returns `AtomTableError::CapExceeded`. Surfaced
    /// distinctly (rather than as `UnsupportedTermShape`) so the distribution
    /// receive loop can detect peer-induced atom flooding and close the
    /// connection cleanly.
    ///
    /// OTP reference: `erts/emulator/beam/external.c` `erts_atom_put` returns
    /// `THE_NON_VALUE` when the atom table is full, causing the decode path to
    /// propagate a failure that the distribution controller (`erts_dist_command`)
    /// uses to tear down the connection.
    #[error("atom table cap exceeded during ETF atom decode")]
    AtomTableCapExceeded,

    /// `binary_to_term([safe], Binary)` rejected a term that contains an atom
    /// not already present in the atom table.
    ///
    /// OTP's `safe` option (`am_safe`, `ERTS_DIST_EXT_BTT_SAFE` in
    /// `erts/emulator/beam/external.c`) forbids the decoder from creating new
    /// atoms -- `erts_atom_get` is used instead of `erts_atom_put` so that
    /// unknown atoms cause a decode error rather than an intern. DREAM mirrors
    /// this by pre-scanning the raw ETF bytes for atom tags and rejecting the
    /// payload when any atom name is not already in the atom table.
    ///
    /// OTP source: `external.c` `binary_to_term_2` atom-tag arm:
    /// `if (flags & ERTS_DIST_EXT_BTT_SAFE) { if (!erts_atom_get(...)) goto error; }`.
    #[error("binary_to_term [safe]: atom not in atom table: {name:?}")]
    SafeAtomRejected {
        /// The atom name that failed the pre-scan lookup.
        name: String,
    },

    /// The term nesting depth exceeded the configured `max_depth` limit.
    ///
    /// DREAM imposes a hard default of 256 levels (a DREAM-specific limit;
    /// OTP's equivalent is the recursive `dec_term` C-stack depth, which
    /// effectively caps at the OS thread stack size). Pass
    /// `{max_term_depth, N}` to `binary_to_term/2` to override.
    #[error("binary_to_term: term depth {depth} exceeds max_depth {max}")]
    DepthLimitExceeded {
        /// The depth at which decoding was aborted.
        depth: u32,
        /// The configured limit.
        max: u32,
    },

    /// The decoded term's total byte footprint exceeded the configured
    /// `max_size_bytes` limit.
    ///
    /// DREAM's default is 32 MB -- the same guard OTP applies to
    /// COMPRESSED_EXT decompression (`dest_len > 32*1024*1024` in
    /// `erts/emulator/beam/external.c`). Pass `{max_term_size, M}` to
    /// `binary_to_term/2` to override.
    #[error("binary_to_term: payload size {size} bytes exceeds max_size_bytes {max}")]
    SizeLimitExceeded {
        /// Bytes consumed when the limit was hit.
        size: usize,
        /// The configured limit.
        max: usize,
    },
}
