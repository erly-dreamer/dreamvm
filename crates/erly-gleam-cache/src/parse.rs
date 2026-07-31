//! Decode and encode Gleam `.cache` bytes.

use bincode::config::{Configuration, Fixint, Limit, LittleEndian};

use crate::error::GleamCacheError;
use crate::types::ModuleInterface;

/// Largest `.cache` file this crate will decode, in bytes.
///
/// A correctness bound in the sense of `docs/stewardship/resilience.md`,
/// not a security limit: real caches are single-digit kilobytes (the
/// largest in this crate's fixture corpus is under 6 KiB) and a whole
/// package's caches together are well under a megabyte. Reaching 64 MiB
/// means something upstream has gone wrong, and stopping cleanly beats
/// discovering it through an allocator abort.
pub const MAX_CACHE_BYTES: usize = 64 * 1024 * 1024;

/// The `bincode` configuration Gleam writes caches with.
///
/// Gleam calls `bincode::config::legacy()` in both directions
/// (`compiler-core/src/metadata.rs`). That configuration is little-endian
/// with fixed-width integers, and it is *positional*: struct field names
/// and enum variant names never reach the wire, only declaration order and
/// variant index. Every type in [`crate::types`] therefore has to match
/// Gleam's field order, variant order, and integer widths exactly.
///
/// Pinned explicitly rather than taken from `bincode`'s default, which is
/// varint-encoded and would silently produce a different format. A future
/// `bincode` major version must not be allowed to move this by changing
/// what `Default` means.
const fn encode_config() -> Configuration<LittleEndian, Fixint> {
    bincode::config::legacy()
}

/// The decode configuration: [`encode_config`] plus a byte budget.
///
/// `legacy()` alone is `NoLimit`, and `bincode`'s `claim_container_read` is a
/// no-op when no limit is configured -- so a twenty-byte file whose first
/// string length prefix claims 2^60 bytes makes `bincode` reach
/// `alloc::vec![0u8; 2^60]` and abort the process. `with_limit` makes the
/// same claim checked. It affects only the decoder's accounting, never the
/// bytes, so decoding and encoding stay on the same format.
///
/// The budget covers what `bincode`'s own `Decode` impls allocate, which
/// through the serde bridge means every `String` field: `deserialize_string`
/// calls `String::decode`, which is `Vec::<u8>::decode`, which claims the
/// length before allocating. It does *not* cover `Vec<T>` for `T` other than
/// `u8`, or `BTreeMap` -- the serde bridge's `deserialize_seq` and
/// `deserialize_map` read the length and hand it to the visitor as a size
/// hint without claiming it. Those are bounded instead by `serde`'s own
/// cautious pre-allocation, which caps a size hint at one mebibyte's worth of
/// elements, after which the decode runs out of input and fails. Both paths
/// end in an error rather than an allocator abort, which is the property that
/// matters; they get there by different routes.
const fn decode_config() -> Configuration<LittleEndian, Fixint, Limit<MAX_CACHE_BYTES>> {
    encode_config().with_limit::<MAX_CACHE_BYTES>()
}

/// Decode a Gleam `.cache` file into a [`ModuleInterface`].
///
/// The input must be the whole file: Gleam writes one module interface per
/// cache with nothing around it, so anything left over is an error rather
/// than something to skip.
///
/// # Errors
///
/// - [`GleamCacheError::TooLarge`] -- input over [`MAX_CACHE_BYTES`].
/// - [`GleamCacheError::Decode`] -- truncated input, a length prefix that
///   runs off the end, an out-of-range enum discriminant, non-UTF-8 in a
///   string field, or an unparseable version string.
/// - [`GleamCacheError::TrailingBytes`] -- a module interface decoded but
///   did not consume the whole input. The usual cause is a cache written
///   by a Gleam release whose `ModuleInterface` has fields this crate does
///   not model.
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

    let (module, consumed): (ModuleInterface, usize) =
        bincode::serde::decode_from_slice(bytes, decode_config())
            .map_err(|source| GleamCacheError::Decode { source })?;

    if consumed != bytes.len() {
        return Err(GleamCacheError::TrailingBytes {
            consumed,
            len: bytes.len(),
        });
    }

    Ok(module)
}

/// Encode a [`ModuleInterface`] back into `.cache` bytes.
///
/// Round-trips with [`parse`], and the bytes are what the Gleam compiler
/// itself would accept -- see the differential test against `gleam-core`.
/// Map-valued fields are written in sorted key order, which Gleam's
/// `HashMap`-backed encoder does not guarantee, so re-encoding a cache is
/// not guaranteed to reproduce its bytes exactly; it produces bytes that
/// decode to the same interface.
///
/// # Errors
///
/// [`GleamCacheError::Encode`] if `bincode` cannot serialise the value.
/// The [`ModuleInterface`] type has no unrepresentable inhabitants, so this
/// is reachable only through an allocation failure inside `bincode`.
pub fn encode(module: &ModuleInterface) -> Result<Vec<u8>, GleamCacheError> {
    bincode::serde::encode_to_vec(module, encode_config())
        .map_err(|source| GleamCacheError::Encode { source })
}
