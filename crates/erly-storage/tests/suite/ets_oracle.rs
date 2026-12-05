//! Differential oracle for the ETS snapshot reader in
//! `erly_storage::ets`.
//!
//! The committed oracle was captured by historical tooling (an OTP-side
//! probe, since retired from the tree). The probe drove
//! `ets:tabfile_info/1` against each fixture `.ets` file for the header
//! metadata (name, kind, protection, named_table, keypos, size,
//! major_version, minor_version, extended_info), then separately opened
//! each snapshot's underlying `disk_log` to extract the trailer values
//! (object_count and md5 hex) when present.
//!
//! This oracle pins header and trailer metadata only. Object payload
//! coverage comes from the trailer MD5 where a fixture carries
//! `md5sum` (witnessed by `verify_md5_real_fixtures` below, which
//! recomputes the digest over the header plus every object payload)
//! and from the writer round-trip tests.
//!
//! We open the same fixture with `erly_storage::ets::open`, collapse
//! the parsed snapshot to the same shape, and compare field-for-field.

use std::fs;
use std::path::PathBuf;

use erly_storage::ets::{EtsExtendedInfo, EtsKind, EtsProtection, open};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct OracleFile {
    entry: Vec<OracleEntry>,
}

#[derive(Debug, Deserialize)]
struct OracleEntry {
    fixture: String,
    name: String,
    kind: String,
    protection: String,
    named_table: bool,
    keypos: u32,
    size: u64,
    major_version: u32,
    minor_version: u32,
    extended_info: Vec<String>,
    /// Object count from trailer `{count, N}`. `None` if not present.
    #[serde(default)]
    trailer_count: Option<u64>,
    /// MD5 hex string from trailer `{md5, Digest}`. `None` if not present.
    #[serde(default)]
    trailer_md5_hex: Option<String>,
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ets")
}

fn load_oracle() -> OracleFile {
    let path = fixtures_dir().join("ets_oracle.toml");
    let text = fs::read_to_string(&path).expect("oracle TOML readable");
    toml::from_str(&text).expect("oracle TOML parseable")
}

fn kind_str(kind: EtsKind) -> &'static str {
    match kind {
        EtsKind::Set => "set",
        EtsKind::Bag => "bag",
        EtsKind::DuplicateBag => "duplicate_bag",
        EtsKind::OrderedSet => "ordered_set",
    }
}

fn protection_str(p: EtsProtection) -> &'static str {
    match p {
        EtsProtection::Public => "public",
        EtsProtection::Protected => "protected",
        EtsProtection::Private => "private",
    }
}

fn extended_info_str(e: EtsExtendedInfo) -> &'static str {
    match e {
        EtsExtendedInfo::ObjectCount => "object_count",
        EtsExtendedInfo::Md5Sum => "md5sum",
    }
}

/// Test that `verify_md5` returns `Some(true)` for the `ordered-set-typical`
/// fixture, which has `extended_info=[object_count, md5sum]` and a real
/// OTP-generated trailer digest. Also confirms `verify_md5` returns `None`
/// for a fixture without `md5sum` in `extended_info`.
#[test]
fn verify_md5_real_fixtures() {
    let fixtures_dir = fixtures_dir();

    // ordered-set-typical has an OTP-computed md5sum trailer.
    let path_with_md5 = fixtures_dir.join("ordered-set-typical/snapshot.ets");
    let snap_with_md5 =
        open(&path_with_md5).unwrap_or_else(|e| panic!("opening ordered-set-typical: {e}"));
    assert_eq!(
        snap_with_md5.verify_md5(),
        Some(true),
        "ordered-set-typical md5 must verify as Some(true)"
    );
    // The same fixture carries object_count; the OTP-recorded count must
    // match the parsed objects too.
    assert!(
        snap_with_md5.verify_count(),
        "ordered-set-typical trailer count must verify against the parsed objects"
    );

    // set-typical has no extended_info -> no md5 trailer.
    let path_no_md5 = fixtures_dir.join("set-typical/snapshot.ets");
    let snap_no_md5 = open(&path_no_md5).unwrap_or_else(|e| panic!("opening set-typical: {e}"));
    assert_eq!(
        snap_no_md5.verify_md5(),
        None,
        "set-typical has no md5sum -> verify_md5 must return None"
    );
}

#[test]
fn oracle_matches_every_fixture() {
    let oracle = load_oracle();
    assert!(!oracle.entry.is_empty(), "oracle TOML must contain entries");

    // Inventory contract: the oracle names every fixture directory that
    // holds a snapshot, exactly once (the oracle TOML itself excluded),
    // so a fixture added without an oracle row -- or a duplicated row --
    // fails here rather than being silently uncovered.
    let mut row_fixtures: Vec<&str> = oracle
        .entry
        .iter()
        .map(|entry| entry.fixture.as_str())
        .collect();
    row_fixtures.sort_unstable();
    assert!(
        row_fixtures.windows(2).all(|w| w[0] != w[1]),
        "oracle rows must not repeat a fixture: {row_fixtures:?}"
    );
    let mut on_disk: Vec<String> = fs::read_dir(fixtures_dir())
        .expect("fixture directory readable")
        .map(|e| {
            e.expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name != "ets_oracle.toml")
        .collect();
    on_disk.sort();
    assert_eq!(
        row_fixtures,
        on_disk.iter().map(String::as_str).collect::<Vec<_>>(),
        "oracle must cover every committed fixture, and only those"
    );

    for entry in &oracle.entry {
        let fixture_path = fixtures_dir().join(&entry.fixture).join("snapshot.ets");

        let snap = open(&fixture_path)
            .unwrap_or_else(|e| panic!("opening fixture {}: {e}", entry.fixture));

        let hdr = snap.header();

        assert_eq!(
            hdr.name.as_str(),
            entry.name,
            "{}: name mismatch (ours={} oracle={})",
            entry.fixture,
            hdr.name.as_str(),
            entry.name
        );

        assert_eq!(
            kind_str(hdr.kind),
            entry.kind.as_str(),
            "{}: kind mismatch",
            entry.fixture
        );

        assert_eq!(
            protection_str(hdr.protection),
            entry.protection.as_str(),
            "{}: protection mismatch",
            entry.fixture
        );

        assert_eq!(
            hdr.named_table, entry.named_table,
            "{}: named_table mismatch",
            entry.fixture
        );

        assert_eq!(
            hdr.keypos, entry.keypos,
            "{}: keypos mismatch",
            entry.fixture
        );

        assert_eq!(hdr.size, entry.size, "{}: size mismatch", entry.fixture);

        assert_eq!(
            hdr.major_version, entry.major_version,
            "{}: major_version mismatch",
            entry.fixture
        );

        assert_eq!(
            hdr.minor_version, entry.minor_version,
            "{}: minor_version mismatch",
            entry.fixture
        );

        let our_ei: Vec<&str> = hdr
            .extended_info
            .iter()
            .map(|e| extended_info_str(*e))
            .collect();
        let oracle_ei: Vec<&str> = entry.extended_info.iter().map(|s| s.as_str()).collect();
        assert_eq!(
            our_ei, oracle_ei,
            "{}: extended_info mismatch",
            entry.fixture
        );

        // Trailer fields.
        let our_count = snap.trailer().and_then(|t| t.object_count);
        assert_eq!(
            our_count, entry.trailer_count,
            "{}: trailer_count mismatch",
            entry.fixture
        );

        let our_md5_hex = snap
            .trailer()
            .and_then(|t| t.md5)
            .map(|arr| arr.iter().map(|b| format!("{b:02x}")).collect::<String>());
        assert_eq!(
            our_md5_hex, entry.trailer_md5_hex,
            "{}: trailer_md5_hex mismatch",
            entry.fixture
        );

        // Trailer presence. A fixture without extended_info must have no
        // trailer item at all; a fixture with extended_info gets its
        // trailer presence from the parser itself (it fails with
        // MissingTrailer otherwise), so the field projections above
        // cannot mask a fabricated empty trailer in either direction.
        if entry.extended_info.is_empty() {
            assert!(
                snap.trailer().is_none(),
                "{}: no extended_info -> no trailer expected",
                entry.fixture
            );
        }
    }
}
