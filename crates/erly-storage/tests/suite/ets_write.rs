//! Writer tests for the ETS snapshot encoder.
//!
//! Two proof layers, strongest last:
//!
//! 1. **Round-trip via our own reader** -- build a header + objects, encode,
//!    [`parse`] back, assert the header, objects, and trailer match. Covers
//!    the no-trailer case and the `[object_count, md5sum]` trailer case
//!    (including that `verify_md5` / `verify_count` accept the written
//!    digest).
//! 2. **Read -> write -> read on a C-BEAM fixture** -- open a committed
//!    OTP-produced `.ets`, re-encode it from its parsed header + objects,
//!    and confirm the re-encoded bytes parse back to an equivalent snapshot,
//!    preserving the runtime `extras` (id / owner / node / ...) as decoded
//!    `Term` values.
//!
//! The authoritative OTP-compat proof lives in the separate `realotp`
//! test target (`tests/realotp`): erly writes a `.ets`, real `escript`
//! on the pinned OTP loads it with `ets:file2tab/2` and prints the rows
//! back, and the test asserts OTP read exactly what we wrote. That GOLD
//! test is skipped (not failed) when `escript` is absent from `PATH`.

use std::path::PathBuf;

use erly_etf::Term;
use erly_storage::ets::{
    EtsExtendedInfo, EtsHeader, EtsKind, EtsProtection, EtsSnapshotError, encode_snapshot, open,
    parse,
};
use erly_symbols::Atom;

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).unwrap()
}

/// A minimal header with only the mandatory keys, no extras, no trailer.
fn header_no_trailer(name: &str, kind: EtsKind) -> EtsHeader {
    EtsHeader {
        name: atom(name),
        kind,
        protection: EtsProtection::Protected,
        named_table: false,
        keypos: 1,
        size: 0,
        major_version: 1,
        minor_version: 0,
        extended_info: Vec::new(),
        extras: Vec::new(),
    }
}

/// `{Int, Atom}` object, the shape the fixtures use.
fn obj(key: u8, val: &str) -> Term {
    Term::Tuple(vec![Term::SmallInteger(key), Term::Atom(atom(val))])
}

#[test]
fn round_trip_no_trailer() {
    let header = header_no_trailer("set_typical_table", EtsKind::Set);
    let objects = vec![obj(1, "alpha"), obj(2, "beta"), obj(3, "gamma")];

    let bytes = encode_snapshot(&header, objects.clone()).expect("encodes");
    let snap = parse(&bytes).expect("written snapshot parses");

    assert_eq!(snap.header().name.as_str(), "set_typical_table");
    assert_eq!(snap.header().kind, EtsKind::Set);
    assert_eq!(snap.header().keypos, 1);
    assert!(snap.header().extended_info.is_empty());
    assert_eq!(snap.objects(), objects.as_slice());
    assert!(snap.trailer().is_none(), "no extended_info -> no trailer");
    // No md5sum requested -> verify_md5 is None.
    assert_eq!(snap.verify_md5(), None);
}

#[test]
fn round_trip_with_count_and_md5_trailer() {
    let mut header = header_no_trailer("ordered_set_typical_table", EtsKind::OrderedSet);
    header.size = 3;
    header.extended_info = vec![EtsExtendedInfo::ObjectCount, EtsExtendedInfo::Md5Sum];

    let objects = vec![obj(1, "alpha"), obj(2, "beta"), obj(3, "gamma")];
    let bytes = encode_snapshot(&header, objects.clone()).expect("encodes");
    let snap = parse(&bytes).expect("written snapshot parses");

    assert_eq!(snap.objects(), objects.as_slice());

    let trailer = snap.trailer().expect("extended_info -> trailer present");
    assert_eq!(trailer.object_count, Some(3));
    assert!(trailer.md5.is_some());

    // The written digest must verify against the written header + objects.
    assert!(snap.verify_count(), "count trailer must match object count");
    assert_eq!(
        snap.verify_md5(),
        Some(true),
        "written md5 must verify against the written items"
    );
}

#[test]
fn count_only_trailer_has_no_md5() {
    let mut header = header_no_trailer("count_only_table", EtsKind::Set);
    header.extended_info = vec![EtsExtendedInfo::ObjectCount];
    let objects = vec![obj(1, "a")];

    let bytes = encode_snapshot(&header, objects).expect("encodes");
    let snap = parse(&bytes).unwrap();
    let trailer = snap.trailer().expect("trailer present");
    assert_eq!(trailer.object_count, Some(1));
    assert_eq!(
        trailer.md5, None,
        "md5sum not requested -> no md5 in trailer"
    );
    assert_eq!(snap.verify_md5(), None);
}

#[test]
fn empty_table_round_trips() {
    let header = header_no_trailer("empty_set_table", EtsKind::Set);
    let bytes = encode_snapshot(&header, Vec::<Term>::new()).expect("encodes");
    let snap = parse(&bytes).unwrap();
    assert_eq!(snap.objects().len(), 0);
    assert!(snap.trailer().is_none());
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ets")
}

/// Read a committed C-BEAM fixture, re-encode it from its parsed header +
/// objects, and confirm the re-encoded snapshot parses back equivalent --
/// preserving the runtime `extras` (id / owner / node / ...) as decoded
/// `Term` values, compared through the typed header. This exercises the
/// writer against real OTP-shaped headers, not just hand-built minimal
/// ones.
#[test]
fn reencode_cbeam_fixtures_round_trips() {
    for fixture in [
        "set-typical",
        "ordered-set-typical",
        "bag-typical",
        "named-table",
    ] {
        let path = fixtures_dir().join(fixture).join("snapshot.ets");
        let orig = open(&path).unwrap_or_else(|e| panic!("opening {fixture}: {e}"));

        let bytes =
            encode_snapshot(orig.header(), orig.objects().iter().cloned()).expect("encodes");
        let re = parse(&bytes).unwrap_or_else(|e| panic!("reparse {fixture}: {e}"));

        assert_eq!(re.header(), orig.header(), "{fixture}: header preserved");
        assert_eq!(re.objects(), orig.objects(), "{fixture}: objects preserved");

        // ordered-set-typical carries md5sum; the re-encoded digest must
        // verify (the writer recomputes it over the re-encoded items).
        if orig
            .header()
            .extended_info
            .contains(&EtsExtendedInfo::Md5Sum)
        {
            assert_eq!(
                re.verify_md5(),
                Some(true),
                "{fixture}: re-encoded md5 must verify"
            );
        }
        if orig
            .header()
            .extended_info
            .contains(&EtsExtendedInfo::ObjectCount)
        {
            assert!(re.verify_count(), "{fixture}: re-encoded count must verify");
        }
    }
}

#[test]
fn encode_snapshot_rejects_unsupported_major_version() {
    let mut header = header_no_trailer("future_table", EtsKind::Set);
    header.major_version = 2;
    let err = encode_snapshot(&header, Vec::<Term>::new()).unwrap_err();
    assert!(
        matches!(
            err,
            EtsSnapshotError::UnsupportedVersion { major: 2, minor: 0 }
        ),
        "expected UnsupportedVersion, got: {err:?}"
    );
}

#[test]
fn encode_snapshot_rejects_canonical_keys_in_extras() {
    let mut header = header_no_trailer("dup_extras", EtsKind::Set);
    header
        .extras
        .push((atom("name"), Term::Atom(atom("override"))));
    let err = encode_snapshot(&header, Vec::<Term>::new()).unwrap_err();
    assert!(
        matches!(err, EtsSnapshotError::InvalidHeader { .. }),
        "expected InvalidHeader for canonical key in extras, got: {err:?}"
    );
}

#[test]
fn encode_snapshot_rejects_zero_keypos_and_invalid_objects() {
    let mut zero_kp = header_no_trailer("bad_kp", EtsKind::Set);
    zero_kp.keypos = 0;
    let err = encode_snapshot(&zero_kp, Vec::<Term>::new()).unwrap_err();
    assert!(
        matches!(err, EtsSnapshotError::InvalidHeader { .. }),
        "expected InvalidHeader for keypos=0, got: {err:?}"
    );

    let mut header = header_no_trailer("needs_arity_2", EtsKind::Set);
    header.keypos = 2;

    let err = encode_snapshot(&header, vec![Term::SmallInteger(42)]).unwrap_err();
    assert!(
        matches!(err, EtsSnapshotError::InvalidObject { index: 0, .. }),
        "expected InvalidObject for non-tuple object, got: {err:?}"
    );

    let short_tuple = Term::Tuple(vec![Term::SmallInteger(1)]);
    let err = encode_snapshot(&header, vec![obj(1, "ok"), short_tuple]).unwrap_err();
    assert!(
        matches!(err, EtsSnapshotError::InvalidObject { index: 1, .. }),
        "expected InvalidObject for short tuple at index 1, got: {err:?}"
    );
}
