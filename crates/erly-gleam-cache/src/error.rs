//! Error type for Gleam cache decode failures.
#![allow(missing_docs)]

use crate::types::Version;

/// Errors that can occur while decoding a Gleam `.cache` file.
#[derive(Debug, thiserror::Error)]
pub enum GleamCacheError {
    /// Cap'n Proto framing failure (truncated input, invalid header,
    /// malformed packed-encoding stream).
    #[error("Cap'n Proto framing error: {detail}")]
    Framing { detail: String },

    /// `requiredVersion` in the cache exceeds the schema floor this crate
    /// vendors. The cache was written by a Gleam release whose schema this
    /// crate does not yet understand.
    #[error(
        "cache requires Gleam >= {cache_required}, but this crate only understands up to {crate_schema}"
    )]
    UnsupportedVersion {
        cache_required: Version,
        crate_schema: Version,
    },

    /// A field declared `Text` in the schema decoded as non-UTF-8 bytes.
    /// Gleam itself rejects non-UTF-8 source, so this is a corruption
    /// indicator.
    #[error("non-UTF-8 bytes in field `{field}`: {detail}")]
    InvalidUtf8 { field: &'static str, detail: String },

    /// A union variant in the schema is unset or carries an out-of-range tag.
    /// Surfaces the schema field so a debugging consumer can correlate against
    /// `schema.capnp`.
    #[error("unrecognised union variant in schema node `{schema_node}`")]
    InvalidUnion { schema_node: &'static str },
}

impl From<capnp::Error> for GleamCacheError {
    fn from(e: capnp::Error) -> Self {
        GleamCacheError::Framing {
            detail: e.to_string(),
        }
    }
}

impl From<capnp::NotInSchema> for GleamCacheError {
    fn from(e: capnp::NotInSchema) -> Self {
        GleamCacheError::Framing {
            detail: e.to_string(),
        }
    }
}
