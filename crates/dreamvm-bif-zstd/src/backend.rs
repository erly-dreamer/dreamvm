//! The zstd codec backend -- the one module that touches the C `zstd` crate.
//!
//! FFI isolation (ADR 0021 necessary-FFI carve-out): every call into libzstd is
//! confined here, exactly as `dreamvm-bif-crypto` confines `ring`. The BIF
//! bodies (`lib.rs`) speak only `&[u8]` / `Vec<u8>` to this module.
//!
//! ## Why C, not pure Rust
//!
//! There is no mature pure-Rust zstd *encoder*: `ruzstd` is decode-only, and the
//! only pure-Rust codec claiming compression (`rust-zstd`) is 0.1.0 and unproven
//! -- staking the compress capability and the ADR 0008 differential on it is not
//! defensible. The C `zstd` crate wraps the same libzstd (1.5.x) OTP itself
//! bundles, so the frames interoperate. If a mature pure-Rust encoder lands, it
//! swaps in behind this module with no change above it.
//!
//! ## Default level
//!
//! libzstd's default compression level is 3 (`ZSTD_CLEVEL_DEFAULT`), matching
//! OTP's `zstd:compress/1`.

/// libzstd's default compression level (`ZSTD_CLEVEL_DEFAULT`), used by
/// `zstd:compress/1`.
pub(crate) const DEFAULT_LEVEL: i32 = 3;

/// Compress `data` into a single zstd frame at `level`.
///
/// The output is a complete, self-contained frame that OTP's `zstd:decompress`
/// reads back to `data` (the cross-impl round-trip the differential asserts).
/// Note zstd frames are NOT canonical: this need not byte-match OTP's compressed
/// output, only decompress to the same bytes.
pub(crate) fn compress(data: &[u8], level: i32) -> std::io::Result<Vec<u8>> {
    zstd::encode_all(data, level)
}

/// Decompress a zstd `frame` back to its original bytes.
///
/// Reads a complete frame produced by any conforming zstd encoder (ours or
/// OTP's libzstd); the byte-exact result is the strong half of the differential.
/// Returns an error for a truncated or malformed frame.
pub(crate) fn decompress(frame: &[u8]) -> std::io::Result<Vec<u8>> {
    zstd::decode_all(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_at_default_level() {
        let data = b"the quick brown fox jumps over the lazy dog".repeat(16);
        let frame = compress(&data, DEFAULT_LEVEL).expect("compress");
        assert!(frame.len() < data.len(), "repetitive data should shrink");
        assert_eq!(decompress(&frame).expect("decompress"), data);
    }

    #[test]
    fn empty_input_round_trips() {
        // OTP's compress("") yields an empty-content frame that decompresses to
        // <<>>; libzstd does the same.
        let frame = compress(b"", DEFAULT_LEVEL).expect("compress empty");
        assert_eq!(decompress(&frame).expect("decompress empty"), b"");
    }

    #[test]
    fn levels_all_round_trip() {
        let data = b"abcabcabcabc".repeat(64);
        for level in [1, 3, 9, 19] {
            let frame = compress(&data, level).expect("compress");
            assert_eq!(
                decompress(&frame).expect("decompress"),
                data,
                "level {level}"
            );
        }
    }

    #[test]
    fn malformed_frame_errors() {
        assert!(decompress(b"not a zstd frame at all").is_err());
    }
}
