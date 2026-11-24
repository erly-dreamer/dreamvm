//! Error type for Gleam cache decode and encode failures.

/// Errors that can occur while decoding or encoding a Gleam `.cache` file.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum GleamCacheError {
    /// The input is larger than [`crate::gleam_cache::MAX_CACHE_BYTES`].
    ///
    /// A cheap up-front rejection on the length of the *input*, checked
    /// before `bitcode` sees anything.
    #[error("cache is {len} bytes, over the {limit} byte limit")]
    TooLarge {
        /// Length of the rejected input.
        len: usize,
        /// The limit it exceeded.
        limit: usize,
    },

    /// The bytes are not a well-formed encoding of a module interface:
    /// truncated input, trailing unconsumed bytes, a length prefix that runs
    /// off the end, an out-of-range enum discriminant, non-UTF-8 in a string
    /// field, or a version string that does not parse.
    #[error("malformed Gleam cache")]
    Decode {
        /// The underlying `bitcode` failure.
        #[source]
        source: bitcode::Error,
    },

    /// The module interface could not be encoded.
    #[error("could not encode Gleam cache")]
    Encode {
        /// The underlying `bitcode` failure.
        #[source]
        source: bitcode::Error,
    },
}
