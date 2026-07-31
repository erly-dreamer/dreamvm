//! Error paths and the hand-written serde adaptors.

use erly_gleam_cache::bigint::{BigInt, Sign};
use erly_gleam_cache::bits::MSB0_ORDER;
use erly_gleam_cache::version::{Identifier, Version};
use erly_gleam_cache::{
    BitIdx, BitSeq, BitSeqError, GleamCacheError, MAX_CACHE_BYTES, parse, probe,
};

mod common;

// ---------------------------------------------------------------------------
// parse: error paths
// ---------------------------------------------------------------------------

#[test]
fn empty_input_is_a_decode_error() {
    assert!(matches!(parse(&[]), Err(GleamCacheError::Decode { .. })));
}

#[test]
fn truncated_input_is_a_decode_error() {
    let bytes = common::fixture("gleam_records");
    for cut in [1, 8, 16, 64, bytes.len() / 2, bytes.len() - 1] {
        assert!(
            matches!(parse(&bytes[..cut]), Err(GleamCacheError::Decode { .. })),
            "truncating to {cut} bytes should be a decode error"
        );
    }
}

#[test]
fn trailing_bytes_are_reported_as_such() {
    let mut bytes = common::fixture("gleam_records");
    let original_len = bytes.len();
    bytes.extend_from_slice(b"trailing");

    match parse(&bytes) {
        Err(GleamCacheError::TrailingBytes { consumed, len }) => {
            assert_eq!(consumed, original_len);
            assert_eq!(len, original_len + 8);
        }
        other => panic!("expected TrailingBytes, got {other:?}"),
    }
}

#[test]
fn oversized_input_is_rejected_before_decoding() {
    // A length header alone; the point is that the size check fires before
    // `bincode` sees anything.
    let bytes = vec![0u8; MAX_CACHE_BYTES + 1];
    match parse(&bytes) {
        Err(GleamCacheError::TooLarge { len, limit }) => {
            assert_eq!(len, MAX_CACHE_BYTES + 1);
            assert_eq!(limit, MAX_CACHE_BYTES);
        }
        other => panic!("expected TooLarge, got {other:?}"),
    }
}

#[test]
fn an_absurd_length_prefix_does_not_allocate() {
    // A `String` field whose length prefix claims 2^60 bytes. With
    // `bincode::config::legacy()` alone this reaches `Vec::with_capacity`
    // and aborts the process; the configured byte limit is what turns it
    // into an error. If this test ever hangs or dies rather than failing,
    // the limit has been dropped from `decode_config`.
    let mut bytes = (1u64 << 60).to_le_bytes().to_vec();
    bytes.extend_from_slice(b"short");
    assert!(matches!(parse(&bytes), Err(GleamCacheError::Decode { .. })));
}

/// The sibling of the test above, on the other allocation path. `String`
/// fields reach `bincode`'s own `Vec::<u8>::decode`, which claims the length
/// against the configured byte budget; a `BTreeMap` or a `Vec<T>` for `T`
/// other than `u8` goes through the serde bridge's `deserialize_map` /
/// `deserialize_seq`, which never claim, and is bounded instead by `serde`'s
/// cautious pre-allocation. Both have to end in an error rather than an
/// allocator abort, so both are pinned.
#[test]
fn an_absurd_map_length_does_not_allocate() {
    // The first three fields of a module interface, then the `types` map's
    // length claiming 2^60 entries. `TypeConstructor` is far larger than one
    // byte, so an unbounded `Vec::with_capacity` here would ask for exabytes.
    let mut bytes = 1u64.to_le_bytes().to_vec();
    bytes.push(b'm');
    bytes.extend_from_slice(&0u32.to_le_bytes()); // Origin::Src
    bytes.extend_from_slice(&1u64.to_le_bytes());
    bytes.push(b'p');
    bytes.extend_from_slice(&(1u64 << 60).to_le_bytes());
    assert!(matches!(parse(&bytes), Err(GleamCacheError::Decode { .. })));
}

#[test]
fn a_flipped_byte_never_panics() {
    let original = common::fixture("gleam_records");
    for index in (0..original.len()).step_by(7) {
        let mut bytes = original.clone();
        bytes[index] ^= 0xff;
        // Either outcome is fine. Panicking, aborting, or hanging is not.
        let _ = parse(&bytes);
    }
}

/// A Gleam 1.15 cache is Cap'n Proto packed, a different format
/// entirely. The build-directory version stamp means a 1.15 cache can
/// never sit next to a 1.16 compiler, so this is not a compatibility
/// path -- but if one is handed to us anyway, it has to fail rather than
/// decode into something.
///
/// The fixture carries a `.legacy` suffix so the regeneration xtask and
/// the corpus loader both ignore it; it is a permanent artefact of a
/// compiler this workspace no longer pins.
#[test]
fn a_gleam_1_15_capn_proto_cache_is_rejected() {
    let bytes = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/gleam_1_15_capnp.cache.legacy"
    ))
    .expect("reading the 1.15 fixture");

    assert!(!probe(&bytes), "probe accepted a Cap'n Proto cache");
    match parse(&bytes) {
        Err(GleamCacheError::Decode { .. } | GleamCacheError::TrailingBytes { .. }) => {}
        other => panic!("expected a decode failure, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// probe
// ---------------------------------------------------------------------------

#[test]
fn probe_accepts_every_fixture() {
    for (name, bytes) in common::fixtures() {
        assert!(probe(&bytes), "{name}: probe rejected a real cache");
    }
}

#[test]
fn probe_rejects_non_caches() {
    let cases: &[(&str, &[u8])] = &[
        ("empty", b""),
        ("short", b"abc"),
        ("beam container", b"FOR1\x00\x00\x01\x00BEAMAtU8"),
        ("etf term", b"\x83\x64\x00\x03foo"),
        ("gzip", b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x00\x03"),
        ("ascii text", b"# a comment\nkey = \"value\"\n"),
        ("all zeroes", &[0u8; 64]),
        ("all ones", &[0xffu8; 64]),
    ];
    for (name, bytes) in cases {
        assert!(!probe(bytes), "{name}: probe accepted a non-cache");
    }
}

#[test]
fn probe_rejects_an_uppercase_module_name() {
    // Gleam module names are lowercase; an otherwise well-shaped header
    // with a capital letter is not one of ours.
    let mut bytes = 3u64.to_le_bytes().to_vec();
    bytes.extend_from_slice(b"Foo");
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&3u64.to_le_bytes());
    bytes.extend_from_slice(b"foo");
    assert!(!probe(&bytes));
}

#[test]
fn probe_rejects_an_out_of_range_origin() {
    let mut bytes = 3u64.to_le_bytes().to_vec();
    bytes.extend_from_slice(b"foo");
    bytes.extend_from_slice(&7u32.to_le_bytes());
    bytes.extend_from_slice(&3u64.to_le_bytes());
    bytes.extend_from_slice(b"bar");
    assert!(!probe(&bytes));
}

#[test]
fn probe_rejects_a_package_length_that_runs_off_the_end() {
    let mut bytes = 3u64.to_le_bytes().to_vec();
    bytes.extend_from_slice(b"foo");
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&4000u64.to_le_bytes());
    assert!(!probe(&bytes));
}

// ---------------------------------------------------------------------------
// BigInt
// ---------------------------------------------------------------------------

#[test]
fn bigint_renders_decimal() {
    let cases: &[(Sign, &[u32], &str)] = &[
        (Sign::NoSign, &[], "0"),
        (Sign::NoSign, &[0], "0"),
        (Sign::Plus, &[42], "42"),
        (Sign::Minus, &[7], "-7"),
        (Sign::Plus, &[u32::MAX], "4294967295"),
        (Sign::Plus, &[0, 1], "4294967296"),
        // 123456789012345678901234567890 in base 2^32, little-endian limbs.
        (
            Sign::Plus,
            &[0x4e3f_0ad2, 0xc373_e0ee, 0x8ee9_0ff6, 0x0000_0001],
            "123456789012345678901234567890",
        ),
    ];
    for (sign, magnitude, expected) in cases {
        let value = BigInt::new(*sign, magnitude.to_vec());
        assert_eq!(value.to_string(), *expected);
    }
}

#[test]
fn bigint_converts_to_i64_when_it_fits() {
    assert_eq!(BigInt::new(Sign::Plus, vec![42]).to_i64(), Some(42));
    assert_eq!(BigInt::new(Sign::Minus, vec![42]).to_i64(), Some(-42));
    assert_eq!(BigInt::new(Sign::NoSign, vec![]).to_i64(), Some(0));
    assert_eq!(
        BigInt::new(Sign::Plus, vec![u32::MAX, 0x7fff_ffff]).to_i64(),
        Some(i64::MAX)
    );
    // 2^64 - 1 does not fit a signed 64-bit integer.
    assert_eq!(
        BigInt::new(Sign::Plus, vec![u32::MAX, u32::MAX]).to_i64(),
        None
    );
    // i64::MAX + 1 is representable only as i64::MIN, and only negative.
    assert_eq!(BigInt::new(Sign::Plus, vec![0, 0x8000_0000]).to_i64(), None);
    assert_eq!(
        BigInt::new(Sign::Minus, vec![0, 0x8000_0000]).to_i64(),
        Some(i64::MIN)
    );
    assert_eq!(BigInt::new(Sign::Plus, vec![1, 1, 1]).to_i64(), None);
}

// ---------------------------------------------------------------------------
// Version
// ---------------------------------------------------------------------------

#[test]
fn version_parses_and_renders() {
    let cases = [
        "0.0.0",
        "1.2.3",
        "1.16.0",
        "1.0.0-alpha",
        "1.0.0-alpha.3",
        "1.0.0-rc1",
        "1.0.0+20130417140000",
        "1.0.0-alpha.3+20130417140000.amd64",
    ];
    for case in cases {
        let parsed = Version::parse(case).unwrap_or_else(|e| panic!("{case}: {e}"));
        assert_eq!(parsed.to_string(), case, "{case} did not render back");
    }

    let full = Version::parse("1.0.0-alpha.3+amd64").expect("parse");
    assert_eq!(
        full.pre,
        vec![
            Identifier::AlphaNumeric("alpha".to_string()),
            Identifier::Numeric(3),
        ]
    );
    assert_eq!(full.build.as_deref(), Some("amd64"));
}

#[test]
fn version_rejects_malformed_strings() {
    for case in [
        "", "1", "1.2", "1.2.3.4", "1.2.x", "1.2.3-", "1.2.3+", "v1.2.3",
    ] {
        assert!(
            Version::parse(case).is_err(),
            "{case} should not have parsed"
        );
    }
}

/// Everything hexpm's own parser refuses. Accepting any of these would give
/// erly a `Version` that renders into a string the Gleam compiler cannot read
/// back, and `1.0.0-01` would additionally round-trip as `1.0.0-1`.
#[test]
fn version_rejects_what_hexpm_rejects() {
    for case in [
        // Leading zeros: hexpm's lexer splits these out as a `LeadingZero`
        // token, which only build metadata accepts.
        "01.0.0",
        "1.02.0",
        "1.0.03",
        "1.0.0-01",
        "1.0.0-alpha.007",
        // Build metadata is alphanumerics and dots only; a hyphen or a
        // second `+` is an `UnexpectedToken` in `plus_build_metadata`.
        "1.0.0+has-hyphen",
        "1.0.0+one+two",
        // Pre-release identifiers are `[0-9A-Za-z-]`.
        "1.0.0-under_score",
        "1.0.0-a.b.",
    ] {
        assert!(
            Version::parse(case).is_err(),
            "{case} should not have parsed"
        );
    }

    // The neighbours that must keep parsing.
    for case in ["0.0.0", "1.0.0-0", "1.0.0-0a", "1.0.0-a-b", "1.0.0+0.1"] {
        let parsed = Version::parse(case).unwrap_or_else(|e| panic!("{case}: {e}"));
        assert_eq!(parsed.to_string(), case, "{case} did not render back");
    }
}

// ---------------------------------------------------------------------------
// bits: the invariants `bitvec`'s own decoder enforces
// ---------------------------------------------------------------------------

/// `bitvec`'s `BitIdx` deserialiser rejects a width that is not the register's
/// bit count and an index at or past it. A derived mirror would accept both
/// and hand back a value no `BitVec` can represent.
#[test]
fn bit_idx_rejects_what_bitvec_rejects() {
    assert!(matches!(
        BitIdx::new(16, 0),
        Err(BitSeqError::WrongWidth { width: 16 })
    ));
    assert!(matches!(
        BitIdx::new(8, 8),
        Err(BitSeqError::IndexOutOfRange { index: 8, width: 8 })
    ));
    let idx = BitIdx::new(8, 7).expect("index 7 fits a u8 store");
    assert_eq!(idx.width(), 8);
    assert_eq!(idx.index(), 7);
}

/// `bitvec`'s `BitSeq` deserialiser rejects an `order` string that is not its
/// own `type_name`, and rejects live bits that run past the backing store.
#[test]
fn bit_seq_rejects_what_bitvec_rejects() {
    let head = BitIdx::new(8, 3).expect("index 3 fits a u8 store");

    match BitSeq::new("bitvec::order::Lsb0".to_string(), head, 1, vec![0]) {
        Err(BitSeqError::UnknownOrder { order }) => assert_eq!(order, "bitvec::order::Lsb0"),
        other => panic!("expected UnknownOrder, got {other:?}"),
    }

    // Three head bits plus fourteen live bits need seventeen, and two bytes
    // hold sixteen.
    match BitSeq::new(MSB0_ORDER.to_string(), head, 14, vec![0, 0]) {
        Err(BitSeqError::TooLong {
            index,
            bits,
            capacity,
        }) => {
            assert_eq!((index, bits, capacity), (3, 14, 16));
        }
        other => panic!("expected TooLong, got {other:?}"),
    }

    // A `bits` value that would overflow the addition rather than merely
    // exceed the store.
    assert!(matches!(
        BitSeq::new(MSB0_ORDER.to_string(), head, u64::MAX, vec![0, 0]),
        Err(BitSeqError::TooLong { .. })
    ));

    let seq = BitSeq::new(MSB0_ORDER.to_string(), head, 13, vec![0x1F, 0xFF])
        .expect("3 + 13 bits fill two bytes exactly");
    assert_eq!(seq.order(), MSB0_ORDER);
    assert_eq!(seq.head(), head);
    assert_eq!(seq.bits(), 13);
    assert_eq!(seq.data(), &[0x1F, 0xFF]);
}

/// The validation has to hold on the decode path too, not only in the
/// constructor: that is the format boundary.
#[test]
fn a_malformed_bit_seq_fails_to_decode() {
    let config = bincode::config::legacy();

    let good = BitSeq::new(
        MSB0_ORDER.to_string(),
        BitIdx::new(8, 0).expect("index 0 fits a u8 store"),
        8,
        vec![0xFF],
    )
    .expect("8 bits fill one byte");
    let bytes = bincode::serde::encode_to_vec(&good, config).expect("encode");
    let (decoded, _): (BitSeq, usize) =
        bincode::serde::decode_from_slice(&bytes, config).expect("decode");
    assert_eq!(decoded, good);

    // The same bytes with the `bits` field raised past the backing store.
    // The four fields are: order (8-byte length + 19 bytes), head (two
    // bytes), bits (8 bytes), data (8-byte length + 1 byte).
    let bits_offset = 8 + MSB0_ORDER.len() + 2;
    let mut corrupt = bytes.clone();
    corrupt[bits_offset..bits_offset + 8].copy_from_slice(&64u64.to_le_bytes());
    assert!(
        bincode::serde::decode_from_slice::<BitSeq, _>(&corrupt, config).is_err(),
        "a BitSeq claiming 64 live bits over one byte of storage must not decode"
    );

    // And with the head width changed from 8 to 16.
    let mut corrupt = bytes.clone();
    corrupt[8 + MSB0_ORDER.len()] = 16;
    assert!(
        bincode::serde::decode_from_slice::<BitSeq, _>(&corrupt, config).is_err(),
        "a BitSeq whose head claims a 16-bit register must not decode"
    );
}

#[test]
fn version_orders_pre_releases_below_their_release() {
    let release = Version::new(1, 0, 0);
    let pre = Version::parse("1.0.0-rc1").expect("parse");
    assert!(pre < release);
    assert!(Version::new(0, 9, 9) < pre);
    // Build metadata is not part of the ordering.
    let with_build = Version::parse("1.0.0+build").expect("parse");
    assert_eq!(release.cmp(&with_build), std::cmp::Ordering::Equal);
}
