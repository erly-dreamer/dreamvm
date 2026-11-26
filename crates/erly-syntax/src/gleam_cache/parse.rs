//! Decode and encode Gleam `.cache` bytes.

use crate::gleam_cache::error::GleamCacheError;
use crate::gleam_cache::types::{ModuleInterface, Warning};

/// Largest `.cache` file this crate will decode, in bytes.
///
/// A correctness bound in the sense of `CONTRIBUTING.md`,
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
/// Two contracts keep the successful encoding domain aligned with what
/// the Gleam compiler reads back unchanged:
///
/// - The output is capped at [`MAX_CACHE_BYTES`], the same bound
///   [`parse`] enforces on its input, so every `Ok` this function
///   returns actually round-trips through [`parse`].
/// - Each warning's `local_types` and `local_value_constructors` naming
///   maps must keep distinct keys under distinct aliases. Gleam models
///   those two maps as bijective maps (`bimap`), so an alias shared by
///   two keys would silently lose pairs on the compiler side.
///
/// # Errors
///
/// - [`GleamCacheError::Encode`] if `bitcode` cannot serialise the value.
///   Every enum mirrored in [`ModuleInterface`] has well under 256 variants
///   (`bitcode`'s serde enum limit), so no valid inhabitant fails to encode.
/// - [`GleamCacheError::TooLarge`] if the encoded form exceeds
///   [`MAX_CACHE_BYTES`].
/// - [`GleamCacheError::DuplicateAlias`] if a warning's naming maps share
///   an alias across keys.
pub fn encode(module: &ModuleInterface) -> Result<Vec<u8>, GleamCacheError> {
    encode_with_limit(module, MAX_CACHE_BYTES)
}

/// The shared encoder body: naming-map validation, serialisation, and an
/// output extent bound. `encode` passes [`MAX_CACHE_BYTES`] so the
/// successful encoder domain matches what [`parse`] accepts.
fn encode_with_limit(module: &ModuleInterface, limit: usize) -> Result<Vec<u8>, GleamCacheError> {
    for warning in &module.warnings {
        if let Warning::Todo { names, .. } = warning {
            check_unique_aliases("local_types", names.local_types.values())?;
            check_unique_aliases(
                "local_value_constructors",
                names.local_value_constructors.values(),
            )?;
        }
    }

    let bytes = bitcode::serialize(module).map_err(|source| GleamCacheError::Encode { source })?;
    if bytes.len() > limit {
        return Err(GleamCacheError::TooLarge {
            len: bytes.len(),
            limit,
        });
    }
    Ok(bytes)
}

/// Reject aliases shared by more than one key in a bijective naming map.
fn check_unique_aliases<'a, I>(field: &'static str, aliases: I) -> Result<(), GleamCacheError>
where
    I: IntoIterator<Item = &'a String>,
{
    let mut seen = std::collections::HashSet::new();
    for alias in aliases {
        if !seen.insert(alias.as_str()) {
            return Err(GleamCacheError::DuplicateAlias {
                field,
                alias: alias.clone(),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gleam_cache::version::Version;

    /// A smallest valid [`ModuleInterface`], for the extent-bound test.
    fn minimal_module() -> ModuleInterface {
        use crate::gleam_cache::types::{LineNumbers, Origin, References};

        ModuleInterface {
            name: "demo".into(),
            origin: Origin::Src,
            package: "pkg".into(),
            types: Default::default(),
            types_value_constructors: Default::default(),
            values: Default::default(),
            accessors: Default::default(),
            line_numbers: LineNumbers {
                line_starts: vec![0],
                length: 0,
                mapping: Default::default(),
            },
            src_path: "src/demo.gleam".into(),
            is_internal: false,
            warnings: Vec::new(),
            minimum_required_version: Version::new(1, 0, 0),
            type_aliases: Default::default(),
            documentation: Vec::new(),
            contains_echo: false,
            references: References::default(),
        }
    }

    /// A serialised interface over the bound is rejected with
    /// [`GleamCacheError::TooLarge`], keeping the successful encoder
    /// domain aligned with the decoder's extent cap. The bound is a
    /// parameter of the encoder body, so the rejection is exercised at a
    /// tiny limit instead of serialising megabytes against the real cap.
    #[test]
    fn encode_rejects_output_over_the_extent_bound() {
        let module = minimal_module();
        let error = encode_with_limit(&module, 8)
            .expect_err("the serialised interface is over the 8-byte bound");
        assert!(
            matches!(error, GleamCacheError::TooLarge { len, limit } if limit == 8 && len > 8),
            "expected TooLarge over the 8-byte bound, got {error:?}"
        );
    }
}
