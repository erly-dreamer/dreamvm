//! Decode and encode Gleam `.cache` bytes.

use crate::gleam_cache::error::GleamCacheError;
use crate::gleam_cache::types::ModuleInterface;

/// Largest `.cache` file this crate will decode, in bytes.
///
/// A correctness bound in the sense of `docs/stewardship/resilience.md`,
/// not a security limit: real caches are single-digit kilobytes (the
/// largest in this crate's fixture corpus is under 4 KiB) and a whole
/// package's caches together are well under a megabyte. Reaching 64 MiB
/// means something upstream has gone wrong, and stopping cleanly beats
/// discovering it through an allocator abort.
pub const MAX_CACHE_BYTES: usize = 64 * 1024 * 1024;

/// Decode a Gleam `.cache` file into a [`ModuleInterface`].
///
/// The input must be the whole file: Gleam writes one module interface per
/// cache with nothing around it (`compiler-core/src/metadata.rs`), and
/// `bitcode::deserialize` requires the decode to reach exact end-of-input,
/// so trailing bytes from unmodelled fields surface as
/// [`GleamCacheError::Decode`].
///
/// # Resource bounds
///
/// Two layers prevent a corrupt cache from reserving unbounded memory:
///
/// 1. Inputs larger than [`MAX_CACHE_BYTES`] are rejected before `bitcode`
///    runs.
/// 2. `bitcode`'s columnar decoders (`StrDecoder`, `LengthDecoder`,
///    `VariantDecoder`, `IntDecoder`) unpack and slice their backing buffers
///    against the remaining input bytes (rejecting sums at or above
///    `HUGE_LEN` and zero-sized sequences above `ZST_LIMIT`) before
///    constructing decoded `String`, `Vec`, or `BTreeMap` values, while
///    `serde`'s `Vec` visitor caps pre-allocation hints at 1 MiB and
///    `BTreeMap` does not pre-allocate from size hints. A twenty-byte file
///    claiming 2^60 bytes or entries therefore fails with an EOF or length
///    error instead of aborting the allocator.
///
/// # Errors
///
/// - [`GleamCacheError::TooLarge`] -- input over [`MAX_CACHE_BYTES`].
/// - [`GleamCacheError::Decode`] -- truncated input, trailing unconsumed
///   bytes, a length prefix that runs off the end, an out-of-range enum
///   discriminant, non-UTF-8 in a string field, or an unparseable version
///   string.
///
/// # Panics
///
/// Never, on any input.
pub fn parse(bytes: &[u8]) -> Result<ModuleInterface, GleamCacheError> {
    if bytes.len() > MAX_CACHE_BYTES {
        return Err(GleamCacheError::TooLarge {
            len: bytes.len(),
            limit: MAX_CACHE_BYTES,
        });
    }

    bitcode::deserialize(bytes).map_err(|source| GleamCacheError::Decode { source })
}

/// Encode a [`ModuleInterface`] back into `.cache` bytes.
///
/// Round-trips with [`parse`], and the bytes are what the Gleam compiler
/// itself accepts -- see the differential test against `gleam-core`.
/// Map-valued fields are written in sorted key order, which Gleam's
/// `HashMap`-backed encoder does not guarantee, so re-encoding a cache is
/// not guaranteed to reproduce its exact byte sequence; it produces bytes
/// that decode to the same interface.
///
/// # Errors
///
/// [`GleamCacheError::Encode`] if `bitcode` cannot serialise the value.
/// Every enum mirrored in [`ModuleInterface`] has well under 256 variants
/// (`bitcode`'s serde enum limit), so no valid inhabitant fails to encode.
pub fn encode(module: &ModuleInterface) -> Result<Vec<u8>, GleamCacheError> {
    bitcode::serialize(module).map_err(|source| GleamCacheError::Encode { source })
}
