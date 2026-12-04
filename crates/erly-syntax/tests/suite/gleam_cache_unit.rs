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
fn an_absurd_length_prefix_is_a_decode_error() {
    // Both absurd-length paths in `bitcode` reject the input as a typed
    // `Decode` error before anything is read:
    // - `1 << 60` (>= `HUGE_LEN`), rejected immediately in `LengthDecoder`.
    // - `1 << 40` (< `HUGE_LEN`), rejected by `StrDecoder`'s `consume_bytes`
    //   (which also happens to avoid allocating the `String`).
    for claimed in [1u64 << 60, 1u64 << 40] {
        let mut bytes = encode_large_bitcode_length(claimed);
        bytes.extend_from_slice(b"short");
        assert!(matches!(parse(&bytes), Err(GleamCacheError::Decode { .. })));
    }
}

#[test]
fn an_absurd_map_length_is_a_decode_error() {
    // First three fields of `ModuleInterface` (`name = "m"`, `Origin::Src`,
    // `package = "p"`), followed by `types` claiming 2^60 or 2^40 entries;
    // both are rejected as typed `Decode` errors.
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
        // Pre-release identifiers are alphanumeric runs joined by single
        // hyphens (hexpm's `identifier()`): a leading, trailing, or doubled
        // hyphen has no token to start with.
        "1.0.0--a",
        "1.0.0-a-",
        "1.0.0-a--b",
        // A hyphen-separated run with a leading zero that fits `u32`
        // lexes as hexpm's `LeadingZero` token, which is not a valid
        // identifier start.
        "1.0.0-a-01",
        "1.0.0-under_score",
        "1.0.0-a.b.",
    ] {
        assert!(
            Version::parse(case).is_err(),
            "{case} should not have parsed"
        );
    }

    // The neighbours that must keep parsing. `04294967296` overflows
    // `u32`, so hexpm's lexer falls back to alphanumeric and accepts it
    // even with a leading zero.
    for case in [
        "0.0.0",
        "1.0.0-0",
        "1.0.0-0a",
        "1.0.0-a-b",
        "1.0.0-ab-1",
        "1.0.0-a-04294967296",
        "1.0.0+0.1",
    ] {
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

// ---------------------------------------------------------------------------
// BigInt: zero-sign states answer consistently
// ---------------------------------------------------------------------------

/// `NoSign` means zero. Whatever magnitude digits ride along with a
/// hand-built zero-sign state, every numeric view must agree: `to_i64`
/// answers `Some(0)` without scanning the limbs, so `Display` must
/// render `0` too (not the stored digits).
#[test]
fn bigint_zero_sign_state_renders_zero_consistently() {
    let value = BigInt::new(Sign::NoSign, vec![5]);
    assert_eq!(value.to_i64(), Some(0));
    assert_eq!(value.to_string(), "0");

    // The limbs are never consulted for a zero-sign value, however many
    // nonzero limbs ride along.
    let limb_loaded = BigInt::new(Sign::NoSign, vec![0, 0, 0, 0, 1]);
    assert_eq!(limb_loaded.to_i64(), Some(0));
    assert_eq!(limb_loaded.to_string(), "0");

    // The canonical zero keeps its usual form, and a nonzero magnitude
    // under a real sign is untouched.
    assert_eq!(BigInt::new(Sign::NoSign, vec![]).to_string(), "0");
    assert_eq!(BigInt::new(Sign::Plus, vec![5]).to_string(), "5");
    assert_eq!(BigInt::new(Sign::Minus, vec![5]).to_string(), "-5");
}

// ---------------------------------------------------------------------------
// encode: the successful domain matches what decode accepts
// ---------------------------------------------------------------------------

/// Gleam keeps the two local naming maps as bijective maps, so two keys
/// sharing one alias would silently lose pairs when the compiler reads
/// the cache back. The encoder refuses such a value instead.
#[test]
fn encode_rejects_duplicate_aliases_in_bijection_maps() {
    let names = |local_types: std::collections::BTreeMap<(String, String), String>| {
        Box::new(erly_syntax::gleam_cache::types::Names {
            local_types,
            ..Default::default()
        })
    };
    let module = |names: Box<erly_syntax::gleam_cache::types::Names>| {
        let mut module = common::minimal_module();
        module.warnings = vec![erly_syntax::gleam_cache::types::Warning::Todo {
            kind: erly_syntax::gleam_cache::types::TodoKind::Keyword,
            location: erly_syntax::gleam_cache::types::SrcSpan { start: 0, end: 4 },
            type_: erly_syntax::gleam_cache::types::Type::Named {
                publicity: erly_syntax::gleam_cache::types::Publicity::Public,
                package: "pkg".into(),
                module: "gleam".into(),
                name: "Int".into(),
                arguments: vec![],
                inferred_variant: None,
            },
            names,
        }];
        module
    };

    let duplicate = module(names(
        [("m".into(), "t1".into()), ("m".into(), "t2".into())]
            .into_iter()
            .map(|(m, t)| ((m, t), "alias".to_string()))
            .collect(),
    ));
    match encode(&duplicate) {
        Err(GleamCacheError::DuplicateAlias { field, alias }) => {
            assert_eq!(field, "local_types");
            assert_eq!(alias, "alias");
        }
        other => panic!("expected DuplicateAlias, got {other:?}"),
    }

    let duplicate_values = module(names(
        [
            (("m".into(), "t1".into()), "a".to_string()),
            (("m".into(), "t2".into()), "a".to_string()),
        ]
        .into_iter()
        .collect(),
    ));
    // The value-constructor map is checked by the same rule.
    let mut with_dup_values = duplicate_values;
    if let Some(erly_syntax::gleam_cache::types::Warning::Todo { names, .. }) =
        with_dup_values.warnings.first_mut()
    {
        names.local_types = Default::default();
        names.local_value_constructors = [
            (("m".into(), "f1".into()), "same".to_string()),
            (("m".into(), "f2".into()), "same".to_string()),
        ]
        .into_iter()
        .collect();
    }
    match encode(&with_dup_values) {
        Err(GleamCacheError::DuplicateAlias { field, .. }) => {
            assert_eq!(field, "local_value_constructors");
        }
        other => panic!("expected DuplicateAlias, got {other:?}"),
    }

    // Distinct aliases encode and round-trip.
    let ok = module(names(
        [
            (("m".into(), "t1".into()), "one".to_string()),
            (("m".into(), "t2".into()), "two".to_string()),
        ]
        .into_iter()
        .collect(),
    ));
    let bytes = encode(&ok).expect("distinct aliases must encode");
    let decoded = parse(&bytes).expect("round trip");
    assert_eq!(ok, decoded);
}

// ---------------------------------------------------------------------------
// FloatValue: hashing agrees with numeric equality
// ---------------------------------------------------------------------------

/// `+0.0 == -0.0`, so the two signed zeroes must hash identically; two
/// distinct values must hash differently.
#[test]
fn float_value_signed_zeroes_are_equal_and_hash_equal() {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let hash = |value: &erly_syntax::gleam_cache::types::FloatValue| {
        let mut hasher = DefaultHasher::new();
        value.hash(&mut hasher);
        hasher.finish()
    };

    let plus = erly_syntax::gleam_cache::types::FloatValue::new(0.0).unwrap();
    let minus = erly_syntax::gleam_cache::types::FloatValue::new(-0.0).unwrap();
    assert_eq!(plus, minus);
    assert_eq!(hash(&plus), hash(&minus));

    let one = erly_syntax::gleam_cache::types::FloatValue::new(1.0).unwrap();
    let neg_one = erly_syntax::gleam_cache::types::FloatValue::new(-1.0).unwrap();
    assert_ne!(one, neg_one);
    assert_ne!(hash(&one), hash(&neg_one));
}

// ---------------------------------------------------------------------------
// Version: one identity across Eq, Hash, and Ord
// ---------------------------------------------------------------------------

/// Versions that differ only in build metadata are the same precedence
/// value, so equality, hashing, and ordering must all agree on them.
#[test]
fn version_collection_laws_hold_across_build_metadata() {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let release = Version::parse("1.0.0").expect("parse");
    let with_build = Version::parse("1.0.0+build").expect("parse");

    assert_eq!(release, with_build);
    assert_eq!(release.cmp(&with_build), std::cmp::Ordering::Equal);

    let hash = |value: &Version| {
        let mut hasher = DefaultHasher::new();
        value.hash(&mut hasher);
        hasher.finish()
    };
    assert_eq!(hash(&release), hash(&with_build));

    // The build text still renders, so the wire form keeps it.
    assert_eq!(with_build.to_string(), "1.0.0+build");

    // Pre-release identity still distinguishes values.
    let pre = Version::parse("1.0.0-rc1").expect("parse");
    assert_ne!(release, pre);
    assert_ne!(hash(&release), hash(&pre));
}

/// hexpm's lexer falls back to `AlphaNumeric` when a numeric token does
/// not fit `u32`, and its serialiser writes the identifier back as text,
/// so a cache carrying such a version must decode instead of failing.
#[test]
fn version_accepts_over_range_numeric_prerelease_like_hexpm() {
    let parsed = Version::parse("1.0.0-4294967296").expect("hexpm accepts this identifier");
    assert_eq!(
        parsed.pre,
        vec![Identifier::AlphaNumeric("4294967296".into())]
    );
    assert_eq!(parsed.to_string(), "1.0.0-4294967296");

    // A leading-zero digit run is still rejected, as hexpm rejects it.
    assert!(Version::parse("1.0.0-01").is_err());

    // The value survives the wire form.
    let mut module = common::minimal_module();
    module.minimum_required_version = parsed;
    let bytes = encode(&module).expect("encode");
    let decoded = parse(&bytes).expect("decode");
    assert_eq!(
        decoded.minimum_required_version.to_string(),
        "1.0.0-4294967296"
    );
}

/// The serialiser renders through the wire grammar and refuses values
/// that would not read back identically, so an interface carrying a
/// hand-built version outside the grammar fails `encode` (mapped to
/// `GleamCacheError::Encode`) instead of producing bytes that decode
/// differently or not at all.
#[test]
fn encode_rejects_versions_that_do_not_survive_the_wire_grammar() {
    let module_with = |version: Version| {
        let mut module = common::minimal_module();
        module.minimum_required_version = version;
        module
    };

    // An empty build string renders `1.0.0+`, which the parser rejects.
    let empty_build = module_with(Version {
        build: Some(String::new()),
        ..Version::new(1, 0, 0)
    });
    assert!(
        matches!(encode(&empty_build), Err(GleamCacheError::Encode { .. })),
        "an empty build string cannot round-trip the wire grammar"
    );

    // An alphanumeric identifier carrying canonical numeric text reparses
    // as Numeric, changing the identifier identity.
    let numeric_alnum = module_with(Version {
        pre: vec![Identifier::AlphaNumeric("42".into())],
        ..Version::new(1, 0, 0)
    });
    assert!(
        matches!(encode(&numeric_alnum), Err(GleamCacheError::Encode { .. })),
        "an all-digit alphanumeric identifier cannot round-trip identity"
    );

    // Grammar-conforming values still encode and round-trip.
    let fine = module_with(Version::parse("1.2.0-rc1+build.7").expect("parse"));
    let bytes = encode(&fine).expect("a well-formed version encodes");
    let decoded = parse(&bytes).expect("round trip");
    assert_eq!(
        decoded.minimum_required_version,
        fine.minimum_required_version
    );
}
