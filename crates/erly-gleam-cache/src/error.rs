//! Error type for Gleam cache decode and encode failures.

/// Errors that can occur while decoding or encoding a Gleam `.cache` file.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum GleamCacheError {
    /// The input is larger than [`crate::MAX_CACHE_BYTES`].
    ///
    /// A cheap up-front rejection on the length of the *input*, checked
    /// before `bincode` sees anything. It is not what stops a corrupt file
    /// from making the decoder reserve memory proportional to a length prefix
    /// it invented -- a twenty-byte file claiming 2^60 elements passes this
    /// check. That is the decode configuration's byte budget; see
    /// [`crate::parse`].
    #[error("cache is {len} bytes, over the {limit} byte limit")]
    TooLarge {
        /// Length of the rejected input.
        len: usize,
        /// The limit it exceeded.
        limit: usize,
    },

    /// The bytes are not a well-formed encoding of a module interface:
    /// truncated input, a length prefix that runs off the end, an
    /// out-of-range enum discriminant, non-UTF-8 in a string field, or a
    /// version string that does not parse.
    #[error("malformed Gleam cache")]
    Decode {
        /// The underlying `bincode` failure.
        #[source]
        source: bincode::error::DecodeError,
    },

    /// The bytes decoded as a module interface but did not use all of the
    /// input.
    ///
    /// A Gleam cache holds exactly one module interface, so trailing bytes
    /// mean the file is not what it claims to be -- most often a cache
    /// written by a Gleam release whose `ModuleInterface` has fields this
    /// crate does not model.
    #[error("decoded {consumed} of {len} bytes; {} trailing bytes", .len - .consumed)]
    TrailingBytes {
        /// Bytes the decode consumed.
        consumed: usize,
        /// Bytes supplied.
        len: usize,
    },

    /// The module interface could not be encoded.
    #[error("could not encode Gleam cache")]
    Encode {
        /// The underlying `bincode` failure.
        #[source]
        source: bincode::error::EncodeError,
    },
}
