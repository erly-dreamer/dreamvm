//! Error paths, probe framing, and the hand-written serde adaptors.

use erly_syntax::gleam_cache::bigint::{BigInt, Sign};
use erly_syntax::gleam_cache::types::{LineNumbers, ModuleInterface, Origin, References};
use erly_syntax::gleam_cache::version::{Identifier, Version};
use erly_syntax::gleam_cache::{GleamCacheError, MAX_CACHE_BYTES, encode, parse, probe};

use super::gleam_cache_common as common;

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
fn trailing_bytes_are_a_decode_error() {
    let mut bytes = common::fixture("gleam_records");
    bytes.extend_from_slice(b"trailing");

    assert!(
        matches!(parse(&bytes), Err(GleamCacheError::Decode { .. })),
        "trailing bytes must fail parse rather than be ignored"
    );
}

#[test]
fn oversized_input_is_rejected_before_decoding() {
    // A length header alone; the point is that the size check fires before
    // `bitcode` sees anything.
    let bytes = vec![0u8; MAX_CACHE_BYTES + 1];
    match parse(&bytes) {
        Err(GleamCacheError::TooLarge { len, limit }) => {
            assert_eq!(len, MAX_CACHE_BYTES + 1);
            assert_eq!(limit, MAX_CACHE_BYTES);
        }
        other => panic!("expected TooLarge, got {other:?}"),
    }
}

/// Encode a single large `bitcode` length (`255` sentinel, `Packing::_64`
/// tag `0`, then 8-byte little-endian `u64`).
fn encode_large_bitcode_length(len: u64) -> Vec<u8> {
    let mut out = vec![255u8, 0u8];
    out.extend_from_slice(&len.to_le_bytes());
    out
}

#[test]
fn an_absurd_length_prefix_does_not_allocate() {
    // Test both paths in `bitcode`:
    // - `1 << 60` (>= `HUGE_LEN`), rejected immediately in `LengthDecoder`.
    // - `1 << 40` (< `HUGE_LEN`), rejected by `StrDecoder`'s `consume_bytes`
    //   before allocating a `String`.
    for claimed in [1u64 << 60, 1u64 << 40] {
        let mut bytes = encode_large_bitcode_length(claimed);
        bytes.extend_from_slice(b"short");
        assert!(matches!(parse(&bytes), Err(GleamCacheError::Decode { .. })));
    }
}

#[test]
fn an_absurd_map_length_does_not_allocate() {
    // First three fields of `ModuleInterface` (`name = "m"`, `Origin::Src`,
    // `package = "p"`), followed by `types` claiming 2^60 or 2^40 entries.
    for claimed in [1u64 << 60, 1u64 << 40] {
        let mut bytes = vec![1u8, b'm', 0u8, 1u8, b'p'];
        bytes.extend_from_slice(&encode_large_bitcode_length(claimed));
        bytes.extend_from_slice(b"short");
        assert!(matches!(parse(&bytes), Err(GleamCacheError::Decode { .. })));
    }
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
/// never sit next to a 1.19 compiler, so this is not a compatibility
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
    assert!(matches!(parse(&bytes), Err(GleamCacheError::Decode { .. })));
}

/// Gleam 1.16..=1.18 caches used `bincode::config::legacy()`, which prefixes
/// `name` with an 8-byte little-endian `u64` length (leaving NUL bytes where
/// `bitcode` puts the module name). Both `probe` and `parse` reject it.
#[test]
fn a_gleam_1_16_bincode_cache_header_is_rejected() {
    let mut bytes = 4u64.to_le_bytes().to_vec();
    bytes.extend_from_slice(b"demo");
    bytes.extend_from_slice(&0u32.to_le_bytes());
    bytes.extend_from_slice(&4u64.to_le_bytes());
    bytes.extend_from_slice(b"demo");
    bytes.extend_from_slice(&[0u8; 32]);

    assert!(!probe(&bytes), "probe accepted a bincode cache header");
    assert!(matches!(parse(&bytes), Err(GleamCacheError::Decode { .. })));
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
fn probe_accepts_long_module_names_at_bitcode_length_boundaries() {
    for name_len in [254usize, 255, 256, 512] {
        let module = ModuleInterface {
            name: "a".repeat(name_len),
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
            src_path: "src/a.gleam".into(),
            is_internal: false,
            warnings: Vec::new(),
            minimum_required_version: Version::new(1, 0, 0),
            type_aliases: Default::default(),
            documentation: Vec::new(),
            contains_echo: false,
            references: References::default(),
        };
        let bytes = encode(&module).expect("encode");
        assert!(
            probe(&bytes),
            "probe rejected encoded cache with {name_len}-byte module name"
        );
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
    let mut bytes = vec![3u8];
    bytes.extend_from_slice(b"Foo");
    bytes.push(0u8);
    bytes.push(3u8);
    bytes.extend_from_slice(b"foo");
    bytes.extend_from_slice(&[0u8; 32]);
    assert!(!probe(&bytes));
}

#[test]
fn probe_rejects_an_out_of_range_origin() {
    let mut bytes = vec![3u8];
    bytes.extend_from_slice(b"foo");
    bytes.push(7u8);
    bytes.push(3u8);
    bytes.extend_from_slice(b"bar");
    bytes.extend_from_slice(&[0u8; 32]);
    assert!(!probe(&bytes));
}

#[test]
fn probe_rejects_an_invalid_package_name() {
    // Slashes are valid in module paths, never in package names.
    let mut bytes = vec![3u8];
    bytes.extend_from_slice(b"foo");
    bytes.push(0u8);
    bytes.push(3u8);
    bytes.extend_from_slice(b"a/b");
    bytes.extend_from_slice(&[0u8; 32]);
    assert!(!probe(&bytes));
}

#[test]
fn probe_rejects_a_package_length_that_runs_off_the_end() {
    let mut bytes = vec![3u8];
    bytes.extend_from_slice(b"foo");
    bytes.push(0u8);
    bytes.extend_from_slice(&[255u8, 4u8]);
    bytes.extend_from_slice(&4000u16.to_le_bytes());
    bytes.extend_from_slice(b"bar");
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
        "1.19.2",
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
