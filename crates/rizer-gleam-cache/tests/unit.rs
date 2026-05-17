//! Unit tests: per-error-variant coverage.
//!
//! Constructs invalid inputs that exercise each `GleamCacheError` variant.
//! The `Framing` and `UnsupportedVersion` variants are triggered by
//! constructed bytes. `InvalidUtf8` has both a parse-path test (corrupting
//! a known text field in a real fixture at the packed-byte level) and a
//! construct-only check confirming the variant's field layout. `InvalidUnion`
//! is construct-only: the error branch is exercised structurally by union
//! dispatch (every `which()` call in parse.rs goes through the same machinery),
//! but the error path itself -- emitted only when `which()` returns an
//! out-of-range discriminant -- is not triggered by the real-fixture corpus.
//! All fixtures are well-formed Gleam 1.15.0 caches; triggering the error
//! branch would require a malformed cache file with a corrupt union discriminant.

use rizer_gleam_cache::{GleamCacheError, SCHEMA_FLOOR, parse};

// ---------------------------------------------------------------------------
// Framing errors
// ---------------------------------------------------------------------------

/// Empty input is not a valid packed Cap'n Proto message.
#[test]
fn framing_error_on_empty_input() {
    let err = parse(&[]).expect_err("empty bytes should fail to parse");
    assert!(
        matches!(err, GleamCacheError::Framing { .. }),
        "expected Framing error, got {:?}",
        err
    );
}

/// Random bytes that are not a valid Cap'n Proto packed stream.
#[test]
fn framing_error_on_garbage_input() {
    let garbage = b"\x00\x01\x02\x03\xff\xfe\xfd\xfc";
    let err = parse(garbage).expect_err("garbage bytes should fail");
    assert!(
        matches!(err, GleamCacheError::Framing { .. }),
        "expected Framing error, got {:?}",
        err
    );
}

/// A single zero byte is not a valid packed message (insufficient data).
#[test]
fn framing_error_on_single_byte() {
    let err = parse(b"\x00").expect_err("single byte should fail");
    assert!(
        matches!(err, GleamCacheError::Framing { .. }),
        "expected Framing error, got {:?}",
        err
    );
}

// ---------------------------------------------------------------------------
// UnsupportedVersion error
// ---------------------------------------------------------------------------

/// SCHEMA_FLOOR is 1.15.0 (the mise.toml-pinned Gleam release).
#[test]
fn schema_floor_is_1_15_0() {
    assert_eq!(SCHEMA_FLOOR.major, 1, "floor major");
    assert_eq!(SCHEMA_FLOOR.minor, 15, "floor minor");
    assert_eq!(SCHEMA_FLOOR.patch, 0, "floor patch");
}

/// A cache with requiredVersion = 999.0.0 must be rejected.
///
/// We build a minimal packed Cap'n Proto Module message using raw byte
/// construction. The wire format is well-specified; this is not fragile
/// as long as the schema stays at version 0 (pre-1.0 field numbering).
///
/// Message layout (unpacked, 18 words):
///   framing:         [0u32, 18u32] -- 1 segment of 18 words
///   word 0:          root struct ptr: offset=0, data=1, ptrs=14
///   word 1:          Module data word (all zeros: is_internal=false etc)
///   words 2..10:     pointer slots 0..8 (null)
///   word 11:         pointer slot 9 = requiredVersion struct ptr
///                    offset=4 (target word 16 from this+1=word 12)
///                    data=2, ptrs=0
///   words 12..15:    pointer slots 10..13 (null)
///   word 16:         Version data: major=999 (lo32), minor=0 (hi32)
///   word 17:         Version data: patch=0 (lo32), unused (hi32)
#[test]
fn unsupported_version_error() {
    let bytes = build_packed_module_with_version(999, 0, 0);
    let err = parse(&bytes).expect_err("version 999.0.0 cache should be rejected");
    assert!(
        matches!(err, GleamCacheError::UnsupportedVersion { .. }),
        "expected UnsupportedVersion, got {:?}",
        err
    );
    if let GleamCacheError::UnsupportedVersion {
        cache_required,
        crate_schema,
    } = err
    {
        assert_eq!(cache_required.major, 999, "cache_required.major");
        assert!(
            crate_schema.major < 999,
            "crate_schema should be < 999, got {}",
            crate_schema
        );
    }
}

/// A cache with requiredVersion = 1.15.0 (equal to SCHEMA_FLOOR) must be accepted.
#[test]
fn floor_version_is_accepted() {
    // 1.15.0 == SCHEMA_FLOOR, so it should parse (the module will have
    // empty fields but no version rejection).
    let bytes = build_packed_module_with_version(1, 15, 0);
    // Should not return UnsupportedVersion. May return other errors
    // (e.g. empty name) but the version check passes.
    let result = parse(&bytes);
    assert!(
        !matches!(result, Err(GleamCacheError::UnsupportedVersion { .. })),
        "floor version 1.15.0 should not be rejected as unsupported"
    );
}

/// A cache with requiredVersion = 0.0.0 (below SCHEMA_FLOOR) must be accepted.
#[test]
fn below_floor_version_is_accepted() {
    let bytes = build_packed_module_with_version(0, 0, 0);
    let result = parse(&bytes);
    assert!(
        !matches!(result, Err(GleamCacheError::UnsupportedVersion { .. })),
        "version 0.0.0 should not be rejected as unsupported"
    );
}

/// Build a packed Cap'n Proto Module message with the given requiredVersion.
///
/// Constructs the minimum Cap'n Proto framing so the version check fires.
/// All other Module fields are zero (empty strings, empty lists). The
/// wire layout matches what `capnp` expects for a root-struct message.
///
/// Message layout (unpacked, 16 words total):
///   framing:       [0u32, 16u32] -- 1 segment of 16 words
///   word 0:        root struct ptr: offset=0, data=1, ptrs=12
///   word 1:        Module data word (all zeros)
///   words 2..9:    pointer slots 0..7 (null)
///   word 10:       pointer slot 8 = requiredVersion struct ptr
///                  offset=3 (target word 14 from word 10+1=11)
///                  data=2, ptrs=0
///   words 11..13:  pointer slots 9..11 (null)
///   word 14:       Version data: major=? (lo32), minor=? (hi32)
///   word 15:       Version data: patch=? (lo32), unused=0 (hi32)
///
/// Module struct layout (from schema_capnp.rs): data=1, pointers=12.
/// requiredVersion is get_pointer_field(8) = pointer slot index 8.
/// Version struct layout: data=2, pointers=0.
fn build_packed_module_with_version(major: u32, minor: u32, patch: u32) -> Vec<u8> {
    let mut segment = [0u64; 16];

    // Root struct pointer (word 0):
    //   lo32 = (0 << 2) | 0 = 0  (offset=0)
    //   hi32 = (12 << 16) | 1 = 0x000C_0001  (ptrs=12, data=1)
    segment[0] = 0x000C_0001_0000_0000u64;

    // Module data word (word 1): all zero.

    // requiredVersion pointer (word 10 = slot 8):
    //   Slot 8 is at word index: 1 (data) + 8 + 1 (root ptr at word 0) = 10.
    //   Target Version struct starts at word 14.
    //   offset = 14 - (10 + 1) = 3.
    //   lo32 = (3 << 2) | 0 = 12 = 0x0C
    //   hi32 = (0 << 16) | 2 = 2  (data=2, ptrs=0)
    segment[10] = ((2u64) << 32) | 12u64;

    // Version struct (words 14..15):
    //   major @0 :UInt32 at data field 0 (bits 0..31 of word 14)
    //   minor @1 :UInt32 at data field 1 (bits 32..63 of word 14)
    //   patch @2 :UInt32 at data field 2 (bits 0..31 of word 15)
    segment[14] = ((minor as u64) << 32) | (major as u64);
    segment[15] = patch as u64;

    // Serialize to bytes (little-endian).
    let mut unpacked = Vec::with_capacity(8 + 16 * 8);
    unpacked.extend_from_slice(&0u32.to_le_bytes()); // 1 segment (count - 1 = 0)
    unpacked.extend_from_slice(&16u32.to_le_bytes()); // 16 words
    for word in &segment {
        unpacked.extend_from_slice(&word.to_le_bytes());
    }

    // Pack using Cap'n Proto's packing algorithm.
    pack_capnp(&unpacked)
}

/// Apply Cap'n Proto's packing algorithm.
///
/// Packing compresses runs of zero bytes. The algorithm processes 8-byte
/// words. Each output group starts with a tag byte where bit i is 1 if
/// byte i of the word is non-zero, followed by the non-zero bytes.
/// Special cases: tag 0x00 emits a zero-count byte; tag 0xFF emits a
/// count of verbatim words.
fn pack_capnp(unpacked: &[u8]) -> Vec<u8> {
    // The framing bytes are NOT packed -- only the segment data is packed.
    // In Cap'n Proto's serialized format the framing table is written
    // un-packed and the segment data follows packed.
    //
    // Actually: `serialize_packed::write_message` writes BOTH the framing
    // AND the segment data as a single packed stream. The framing is
    // already structured as 8-byte-aligned words that are packable.
    //
    // For simplicity we use the capnp crate's own packer. The format
    // expected by `serialize_packed::read_message` is the full stream
    // including the (packed) framing words.
    //
    // Luckily, capnp-rs exposes `write_packed_message_to_words` which
    // accepts a byte slice and writes the packed form. But that function
    // doesn't exist in the public API; `write_message` only works with a
    // message builder.
    //
    // The simplest alternative: use capnp's packed stream writer directly.
    // We'll call `capnp::serialize_packed::write_packed_message_to_words`
    // if it exists, or implement a minimal packer ourselves.
    //
    // A minimal correct packer for our purposes (all-zero or sparse data):
    let mut out = Vec::new();
    let mut i = 0;
    while i < unpacked.len() {
        if i + 8 > unpacked.len() {
            break; // Only process complete 8-byte words.
        }
        let word = &unpacked[i..i + 8];
        let mut tag: u8 = 0;
        let mut nonzero: Vec<u8> = Vec::new();
        for (bit, &byte) in word.iter().enumerate() {
            if byte != 0 {
                tag |= 1 << bit;
                nonzero.push(byte);
            }
        }
        out.push(tag);
        if tag == 0x00 {
            // Count of following zero words (excluding this one).
            let mut zero_count = 0u8;
            let mut j = i + 8;
            while j + 8 <= unpacked.len() && zero_count < 255 {
                let next_word = &unpacked[j..j + 8];
                if next_word.iter().all(|&b| b == 0) {
                    zero_count += 1;
                    j += 8;
                } else {
                    break;
                }
            }
            out.push(zero_count);
            i += 8 + (zero_count as usize * 8);
        } else if tag == 0xff {
            out.extend_from_slice(&nonzero);
            // Count of following verbatim words.
            let mut verbatim_count = 0u8;
            let mut j = i + 8;
            while j + 8 <= unpacked.len() && verbatim_count < 255 {
                verbatim_count += 1;
                j += 8;
            }
            out.push(verbatim_count);
            for k in 0..verbatim_count as usize {
                let start = i + 8 + k * 8;
                if start + 8 <= unpacked.len() {
                    out.extend_from_slice(&unpacked[start..start + 8]);
                }
            }
            i += 8 + (verbatim_count as usize * 8);
        } else {
            out.extend_from_slice(&nonzero);
            i += 8;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// InvalidUtf8: parse-path test
// ---------------------------------------------------------------------------
//
// Approach: load `gleam_stdlib_option.cache`, locate the known packed-byte
// sequence for the module.name text field in the Cap'n Proto packed stream,
// and corrupt one content byte (ASCII 'r' -> 0xFF) inside the packed word.
// The 0xFF tag byte marks the start of an all-non-zero 8-byte word; the
// bytes that follow are raw content. Replacing a content byte with 0xFF does
// not disturb the framing (the tag and verbatim-count bytes remain intact)
// but makes the decoded text field contain a non-UTF-8 byte sequence.
//
// The fixture's module.name is "rizer_fixture_option". In the packed stream,
// the first 8 chars ("rizer_fi") appear verbatim after a 0xFF tag:
//   [0xFF, b'r', b'i', b'z', b'e', b'r', b'_', b'f', b'i']
//      ^--- tag byte (all 8 non-zero)
//           ^--- first content byte of the name ('r')
// After corruption the 'r' becomes 0xFF, producing a non-UTF-8 first byte.
//
// We assert the result is `Err(GleamCacheError::InvalidUtf8 { field: "module.name", .. })`.

fn fixture_bytes(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("could not read fixture {name}: {e}"))
}

/// Corrupt one byte in a packed Cap'n Proto text field to produce invalid UTF-8.
///
/// The packed stream for the module.name "rizer_fixture_option" begins with
/// the sequence `[0xFF, b'r', b'i', b'z', b'e', b'r', b'_', b'f', b'i']`.
/// The 0xFF is the tag byte for an all-non-zero 8-byte word; the 8 bytes that
/// follow are the raw content ("rizer_fi", the first 8 chars of the name).
/// We replace the first content byte ('r') with 0xFF, which is invalid UTF-8
/// and leaves the packed framing intact (only content bytes are changed).
fn corrupt_module_name_field(fixture: &[u8]) -> Vec<u8> {
    let target: &[u8] = &[0xFF, b'r', b'i', b'z', b'e', b'r', b'_', b'f', b'i'];
    let pos = fixture
        .windows(target.len())
        .position(|w| w == target)
        .expect(
            "packed 'rizer_fixture_option' name sequence not found in fixture; \
             regenerate with `cargo xtask gen-gleam-cache-fixtures`",
        );
    // pos points to the 0xFF tag byte; pos+1 is the first content byte ('r').
    let mut corrupted = fixture.to_vec();
    corrupted[pos + 1] = 0xFF;
    corrupted
}

#[test]
fn parse_returns_invalid_utf8_on_corrupt_text_field() {
    let fixture = fixture_bytes("gleam_stdlib_option.cache");
    let corrupted = corrupt_module_name_field(&fixture);

    let err = parse(&corrupted).expect_err("corrupted text field must produce a parse error");

    assert!(
        matches!(
            err,
            GleamCacheError::InvalidUtf8 {
                field: "module.name",
                ..
            }
        ),
        "expected InvalidUtf8 {{ field: \"module.name\", .. }}, got {:?}",
        err
    );
}

// ---------------------------------------------------------------------------
// Error-variant construct checks
// ---------------------------------------------------------------------------
//
// These verify each error variant's field layout and Display output.
// `InvalidUtf8` also has a parse-path test above that exercises the actual
// decode path. `InvalidUnion` is construct-only: the error branch is exercised
// structurally by union dispatch, but the error path itself -- emitted only
// when `which()` returns an out-of-range discriminant -- is not triggered by
// the real-fixture corpus. All fixtures are well-formed Gleam 1.15.0 caches;
// triggering the error branch requires a malformed cache with a corrupt
// union discriminant, which the fixture set does not include.

#[test]
fn invalid_utf8_error_variant_accessible() {
    let err: GleamCacheError = GleamCacheError::InvalidUtf8 {
        field: "module.name",
        detail: "bad bytes".to_string(),
    };
    assert!(
        matches!(err, GleamCacheError::InvalidUtf8 { .. }),
        "InvalidUtf8 variant must exist"
    );
    let disp = format!("{err}");
    assert!(
        disp.contains("module.name"),
        "Display should include field name"
    );
}

#[test]
fn invalid_union_error_variant_accessible() {
    let err: GleamCacheError = GleamCacheError::InvalidUnion {
        schema_node: "Type",
    };
    assert!(
        matches!(err, GleamCacheError::InvalidUnion { .. }),
        "InvalidUnion variant must exist"
    );
    let disp = format!("{err}");
    assert!(
        disp.contains("Type"),
        "Display should include schema node name"
    );
}

#[test]
fn framing_error_variant_accessible() {
    let err: GleamCacheError = GleamCacheError::Framing {
        detail: "truncated".to_string(),
    };
    let disp = format!("{err}");
    assert!(disp.contains("truncated"), "Display should include detail");
}

// ---------------------------------------------------------------------------
// Framing errors: truncated real fixtures
// ---------------------------------------------------------------------------
//
// These tests exercise truncation at three cut points -- 1 byte, half-length,
// and length-1 -- producing different code paths than the synthetic-byte tests
// above. A real fixture's packed stream is well-formed up to the truncation
// point; the decoder detects the premature end and returns Framing.
//
// The smallest fixture (gleam_stdlib_result.cache) is used to keep I/O minimal.

#[test]
fn framing_error_on_truncated_real_fixture_at_1() {
    let bytes = fixture_bytes("gleam_stdlib_result.cache");
    assert!(bytes.len() > 1, "fixture must have more than 1 byte");
    let truncated = &bytes[..1];
    let err = parse(truncated).expect_err("fixture truncated to 1 byte must fail");
    assert!(
        matches!(err, GleamCacheError::Framing { .. }),
        "expected Framing error on 1-byte truncation, got {:?}",
        err
    );
}

#[test]
fn framing_error_on_truncated_real_fixture_at_half() {
    let bytes = fixture_bytes("gleam_stdlib_result.cache");
    let half = bytes.len() / 2;
    assert!(half > 0, "fixture must be long enough to halve");
    let truncated = &bytes[..half];
    let err = parse(truncated).expect_err("fixture truncated to half length must fail");
    assert!(
        matches!(err, GleamCacheError::Framing { .. }),
        "expected Framing error on half-length truncation, got {:?}",
        err
    );
}

#[test]
fn framing_error_on_truncated_real_fixture_at_length_minus_1() {
    let bytes = fixture_bytes("gleam_stdlib_result.cache");
    assert!(bytes.len() > 1, "fixture must have more than 1 byte");
    let truncated = &bytes[..bytes.len() - 1];
    let err = parse(truncated).expect_err("fixture truncated by 1 byte must fail");
    assert!(
        matches!(err, GleamCacheError::Framing { .. }),
        "expected Framing error on (length-1) truncation, got {:?}",
        err
    );
}
