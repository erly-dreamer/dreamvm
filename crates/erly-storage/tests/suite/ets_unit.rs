//! Per-error-variant unit tests using hand-built byte sequences.
//!
//! The error-variant tests construct the smallest valid (or
//! intentionally broken) disk_log binary that exercises one
//! `EtsSnapshotError` variant and assert the correct error is returned.
//! The happy-path and verification tests below build valid snapshots
//! and pin the parsed header, objects, trailer, and the `verify_count`
//! / `verify_md5` results.
//!
//! Helper: `frame_term(term)` encodes a `Term` to ETF and wraps it in
//! a disk_log item frame (4-byte size + BIGMAGICHEAD + payload). The
//! test helpers build complete files by prepending the 8-byte disk_log
//! file header.

use erly_etf::{Term, encode_with_prefix};
use erly_symbols::Atom;

use erly_storage::ets::{
    DiskLogError, EtsExtendedInfo, EtsKind, EtsProtection, EtsSnapshotError, parse,
};

use std::error::Error as _;

// ---------------------------------------------------------------------------
// Low-level framing helpers
// ---------------------------------------------------------------------------

/// disk_log file header: LOGMAGIC + CLOSED status (8 bytes).
const FILE_HEADER: [u8; 8] = [0x01, 0x02, 0x03, 0x04, 0x63, 0x58, 0x4d, 0x0b];

/// BIGMAGICHEAD as a big-endian u32.
const BIGMAGIC: u32 = 1_649_888_321; // 0x62574c41

/// Wrap an ETF-encoded payload into a disk_log item frame.
///
/// Frame layout for payloads < 65528 bytes (all our test cases):
///   [size:4be][BIGMAGICHEAD:4be][payload]
fn frame_term(term: &Term) -> Vec<u8> {
    let payload = encode_with_prefix(term);
    let mut frame = Vec::with_capacity(8 + payload.len());
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(&BIGMAGIC.to_be_bytes());
    frame.extend_from_slice(&payload);
    frame
}

/// Build a complete single-item disk_log file from a term (for header-only
/// or single-entry files). The file is CLOSED status.
fn single_item_file(term: &Term) -> Vec<u8> {
    let mut file = FILE_HEADER.to_vec();
    file.extend(frame_term(term));
    file
}

/// Build a complete disk_log file with a header term and a list of
/// additional terms (objects or trailer).
fn multi_item_file(header: &Term, rest: &[Term]) -> Vec<u8> {
    let mut file = FILE_HEADER.to_vec();
    file.extend(frame_term(header));
    for t in rest {
        file.extend(frame_term(t));
    }
    file
}

// ---------------------------------------------------------------------------
// Term builders for minimal valid headers
// ---------------------------------------------------------------------------

/// Atom helper.
fn atom(s: &str) -> Term {
    Term::Atom(Atom::from_str(s).expect("valid atom"))
}

/// Build a 2-tuple `{Key, Value}` as an element of the header outer-tuple.
///
/// The on-disk ETS header is produced by `list_to_tuple(ets:info(Tab) ++ ExtraKVs)`
/// where `ets:info/1` returns a proplist `[{k,v}, ...]`. So `list_to_tuple` of
/// a proplist yields a tuple of 2-tuples: `{{k1,v1}, {k2,v2}, ...}`.
fn kv(key: &str, val: Term) -> Term {
    Term::Tuple(vec![atom(key), val])
}

/// Build a minimal valid header tuple for a `set` table named `test_table`.
///
/// Shape: `{{k1,v1}, {k2,v2}, ...}` -- a tuple of 2-tuples, as written by OTP.
fn minimal_header_term() -> Term {
    Term::Tuple(vec![
        kv("name", atom("test_table")),
        kv("type", atom("set")),
        kv("protection", atom("protected")),
        kv("named_table", atom("true")),
        kv("keypos", Term::SmallInteger(1)),
        kv("size", Term::SmallInteger(0)),
        kv("major_version", Term::SmallInteger(1)),
        kv("minor_version", Term::SmallInteger(0)),
        kv("extended_info", Term::Nil),
    ])
}

/// Build a valid trailer term for the given info list.
fn end_of_table_trailer(info: Vec<Term>) -> Term {
    let info_list = if info.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements: info,
            tail: Box::new(Term::Nil),
        }
    };
    Term::List {
        elements: vec![atom("$end_of_table"), info_list],
        tail: Box::new(Term::Nil),
    }
}

// Bring Atom::from_str into scope for convenience in tests.
use std::str::FromStr;

// ---------------------------------------------------------------------------
// Error variant tests
// ---------------------------------------------------------------------------

#[test]
fn bad_disk_log_magic() {
    // Corrupt the LOGMAGIC bytes.
    let mut bytes = FILE_HEADER.to_vec();
    bytes[0] = 0xff;
    let err = parse(&bytes).unwrap_err();
    assert!(
        matches!(err, EtsSnapshotError::DiskLog(_)),
        "expected DiskLog error, got: {err:?}"
    );
}

#[test]
fn disk_log_error_exposes_its_source() {
    let mut bytes = FILE_HEADER.to_vec();
    bytes[0] = 0xff;
    let err = parse(&bytes).unwrap_err();
    let EtsSnapshotError::DiskLog(inner) = &err else {
        panic!("expected DiskLog error, got: {err:?}");
    };
    let source = err
        .source()
        .and_then(|s| s.downcast_ref::<DiskLogError>())
        .expect("DiskLog variant must expose its disk_log cause through Error::source");
    assert!(
        std::ptr::eq(source, inner),
        "source must be the wrapped DiskLogError itself"
    );
}

#[test]
fn empty_file_returns_invalid_header() {
    // Valid disk_log header but no items at all.
    let bytes = FILE_HEADER.to_vec();
    let err = parse(&bytes).unwrap_err();
    assert!(
        matches!(err, EtsSnapshotError::InvalidHeader { .. }),
        "expected InvalidHeader, got: {err:?}"
    );
}

#[test]
fn missing_mandatory_key_keypos() {
    // Header tuple of 2-tuples that omits `keypos`.
    let header = Term::Tuple(vec![
        kv("name", atom("test_table")),
        kv("type", atom("set")),
        kv("protection", atom("protected")),
        kv("named_table", atom("true")),
        // keypos deliberately omitted.
        kv("size", Term::SmallInteger(0)),
        kv("major_version", Term::SmallInteger(1)),
        kv("minor_version", Term::SmallInteger(0)),
        kv("extended_info", Term::Nil),
    ]);
    let bytes = single_item_file(&header);
    let err = parse(&bytes).unwrap_err();
    assert!(
        matches!(err, EtsSnapshotError::MissingHeaderKey { key: "keypos" }),
        "expected MissingHeaderKey {{key: keypos}}, got: {err:?}"
    );
}

#[test]
fn missing_mandatory_key_name() {
    // Header tuple of 2-tuples that omits `name`.
    let header = Term::Tuple(vec![
        // name deliberately omitted.
        kv("type", atom("set")),
        kv("protection", atom("protected")),
        kv("named_table", atom("true")),
        kv("keypos", Term::SmallInteger(1)),
        kv("size", Term::SmallInteger(0)),
        kv("major_version", Term::SmallInteger(1)),
        kv("minor_version", Term::SmallInteger(0)),
        kv("extended_info", Term::Nil),
    ]);
    let bytes = single_item_file(&header);
    let err = parse(&bytes).unwrap_err();
    assert!(
        matches!(err, EtsSnapshotError::MissingHeaderKey { key: "name" }),
        "expected MissingHeaderKey {{key: name}}, got: {err:?}"
    );
}

#[test]
fn unsupported_major_version() {
    // major_version = 2 triggers UnsupportedVersion.
    let header = Term::Tuple(vec![
        kv("name", atom("test_table")),
        kv("type", atom("set")),
        kv("protection", atom("protected")),
        kv("named_table", atom("true")),
        kv("keypos", Term::SmallInteger(1)),
        kv("size", Term::SmallInteger(0)),
        kv("major_version", Term::SmallInteger(2)), // <-- unsupported
        kv("minor_version", Term::SmallInteger(0)),
        kv("extended_info", Term::Nil),
    ]);
    let bytes = single_item_file(&header);
    let err = parse(&bytes).unwrap_err();
    assert!(
        matches!(
            err,
            EtsSnapshotError::UnsupportedVersion { major: 2, minor: 0 }
        ),
        "expected UnsupportedVersion, got: {err:?}"
    );
}

#[test]
fn malformed_trailer_atom_not_end_of_table() {
    // The trailer list's head is 'not_end_of_table' instead of '$end_of_table',
    // so the parser does not recognise the item as a trailer. With
    // extended_info non-empty a real trailer is required, so the parse
    // raises MissingTrailer.
    let header = Term::Tuple(vec![
        kv("name", atom("test_table")),
        kv("type", atom("set")),
        kv("protection", atom("protected")),
        kv("named_table", atom("true")),
        kv("keypos", Term::SmallInteger(1)),
        kv("size", Term::SmallInteger(0)),
        kv("major_version", Term::SmallInteger(1)),
        kv("minor_version", Term::SmallInteger(0)),
        kv(
            "extended_info",
            Term::List {
                elements: vec![atom("object_count")],
                tail: Box::new(Term::Nil),
            },
        ),
    ]);
    // Build a trailer-shaped item with the wrong sentinel atom.
    let bad_trailer = Term::List {
        elements: vec![atom("not_end_of_table"), Term::Nil],
        tail: Box::new(Term::Nil),
    };
    let bytes = multi_item_file(&header, std::slice::from_ref(&bad_trailer));
    let err = parse(&bytes).unwrap_err();
    assert!(
        matches!(err, EtsSnapshotError::MissingTrailer { .. }),
        "expected MissingTrailer, got: {err:?}"
    );

    // The same item against a header with empty extended_info: no
    // trailer is required, and the unrecognised item is returned as an
    // object row, verbatim and in file order.
    let header_no_ei = Term::Tuple(vec![
        kv("name", atom("test_table")),
        kv("type", atom("set")),
        kv("protection", atom("protected")),
        kv("named_table", atom("true")),
        kv("keypos", Term::SmallInteger(1)),
        kv("size", Term::SmallInteger(0)),
        kv("major_version", Term::SmallInteger(1)),
        kv("minor_version", Term::SmallInteger(0)),
        kv("extended_info", Term::Nil),
    ]);
    let bytes = multi_item_file(&header_no_ei, std::slice::from_ref(&bad_trailer));
    let snap = parse(&bytes).expect("parses when no trailer is required");
    assert_eq!(snap.trailer(), None);
    assert_eq!(
        snap.objects(),
        [bad_trailer].as_slice(),
        "the wrong-sentinel item must be retained as an object"
    );
}

#[test]
fn missing_trailer_when_extended_info_set() {
    // Header declares extended_info=[md5sum] but no trailer item follows.
    let header = Term::Tuple(vec![
        kv("name", atom("test_table")),
        kv("type", atom("set")),
        kv("protection", atom("protected")),
        kv("named_table", atom("true")),
        kv("keypos", Term::SmallInteger(1)),
        kv("size", Term::SmallInteger(0)),
        kv("major_version", Term::SmallInteger(1)),
        kv("minor_version", Term::SmallInteger(0)),
        kv(
            "extended_info",
            Term::List {
                elements: vec![atom("md5sum")],
                tail: Box::new(Term::Nil),
            },
        ),
    ]);
    // No trailer item -- only one object row.
    let row = Term::Tuple(vec![Term::SmallInteger(1), atom("value")]);
    let bytes = multi_item_file(&header, &[row]);
    let err = parse(&bytes).unwrap_err();
    assert!(
        matches!(err, EtsSnapshotError::MissingTrailer { ref extended_info }
            if extended_info.contains(&EtsExtendedInfo::Md5Sum)),
        "expected MissingTrailer with Md5Sum, got: {err:?}"
    );
}

#[test]
fn trailer_with_extra_elements_is_invalid() {
    // OTP writes the trailer as the exact two-element list
    // `['$end_of_table', List]` and every read path matches that exact
    // shape (ets.erl write + md5_and_convert + scan_for_endinfo). A
    // three-element list `['$end_of_table', InfoList, bogus]` is
    // malformed -- the parser must fail loud rather than silently
    // discarding the trailing element.
    let header = Term::Tuple(vec![
        kv("name", atom("test_table")),
        kv("type", atom("set")),
        kv("protection", atom("protected")),
        kv("named_table", atom("true")),
        kv("keypos", Term::SmallInteger(1)),
        kv("size", Term::SmallInteger(0)),
        kv("major_version", Term::SmallInteger(1)),
        kv("minor_version", Term::SmallInteger(0)),
        kv(
            "extended_info",
            Term::List {
                elements: vec![atom("object_count")],
                tail: Box::new(Term::Nil),
            },
        ),
    ]);
    let info_list = Term::List {
        elements: vec![Term::Tuple(vec![atom("count"), Term::SmallInteger(1)])],
        tail: Box::new(Term::Nil),
    };
    let bad_trailer = Term::List {
        elements: vec![atom("$end_of_table"), info_list, atom("bogus")],
        tail: Box::new(Term::Nil),
    };
    let bytes = multi_item_file(&header, &[bad_trailer]);
    let err = parse(&bytes).unwrap_err();
    assert!(
        matches!(err, EtsSnapshotError::InvalidTrailer { .. }),
        "expected InvalidTrailer for a three-element trailer, got: {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Happy path tests: each table kind
// ---------------------------------------------------------------------------

#[test]
fn happy_path_set_table() {
    let header = minimal_header_term();
    let row1 = Term::Tuple(vec![Term::SmallInteger(1), atom("alpha")]);
    let row2 = Term::Tuple(vec![Term::SmallInteger(2), atom("beta")]);
    let bytes = multi_item_file(&header, &[row1.clone(), row2.clone()]);
    let snap = parse(&bytes).expect("parses");
    assert_eq!(snap.header().kind, EtsKind::Set);
    assert_eq!(snap.header().protection, EtsProtection::Protected);
    assert!(snap.header().named_table);
    assert_eq!(snap.header().keypos, 1);
    assert_eq!(snap.objects().len(), 2);
    // Objects come back in file order with their full contents.
    assert_eq!(snap.objects(), [row1, row2].as_slice());
    assert_eq!(snap.trailer(), None);
}

#[test]
fn happy_path_bag_table() {
    let header = Term::Tuple(vec![
        kv("name", atom("bag_table")),
        kv("type", atom("bag")),
        kv("protection", atom("public")),
        kv("named_table", atom("false")),
        kv("keypos", Term::SmallInteger(1)),
        kv("size", Term::SmallInteger(4)),
        kv("major_version", Term::SmallInteger(1)),
        kv("minor_version", Term::SmallInteger(0)),
        kv("extended_info", Term::Nil),
    ]);
    // Two objects share key 1: a bag keeps both distinct objects per
    // key, so all four written rows come back verbatim in file order.
    let rows: Vec<Term> = [(1, "first"), (1, "second"), (2, "val"), (3, "val")]
        .into_iter()
        .map(|(k, v)| Term::Tuple(vec![Term::SmallInteger(k), atom(v)]))
        .collect();
    let bytes = multi_item_file(&header, &rows);
    let snap = parse(&bytes).expect("parses");
    assert_eq!(snap.header().kind, EtsKind::Bag);
    assert_eq!(snap.objects().len(), 4);
    assert_eq!(
        snap.objects(),
        rows.as_slice(),
        "bag keeps both same-key objects, in file order"
    );
}

#[test]
fn happy_path_duplicate_bag_table() {
    let header = Term::Tuple(vec![
        kv("name", atom("dup_bag_table")),
        kv("type", atom("duplicate_bag")),
        kv("protection", atom("private")),
        kv("named_table", atom("true")),
        kv("keypos", Term::SmallInteger(2)),
        kv("size", Term::SmallInteger(0)),
        kv("major_version", Term::SmallInteger(1)),
        kv("minor_version", Term::SmallInteger(0)),
        kv("extended_info", Term::Nil),
    ]);
    // Two byte-identical rows: a duplicate_bag keeps duplicates, so
    // deduplicating identical rows would drop the second copy here.
    let row = Term::Tuple(vec![atom("value"), Term::SmallInteger(1)]);
    let bytes = multi_item_file(&header, &[row.clone(), row.clone()]);
    let snap = parse(&bytes).expect("parses");
    assert_eq!(snap.header().kind, EtsKind::DuplicateBag);
    assert_eq!(snap.header().protection, EtsProtection::Private);
    assert_eq!(snap.header().keypos, 2);
    assert_eq!(
        snap.objects(),
        [row.clone(), row].as_slice(),
        "both byte-identical rows must come back, in file order"
    );
}

#[test]
fn happy_path_ordered_set_with_trailer() {
    let header = Term::Tuple(vec![
        kv("name", atom("ordered_table")),
        kv("type", atom("ordered_set")),
        kv("protection", atom("protected")),
        kv("named_table", atom("true")),
        kv("keypos", Term::SmallInteger(1)),
        kv("size", Term::SmallInteger(2)),
        kv("major_version", Term::SmallInteger(1)),
        kv("minor_version", Term::SmallInteger(0)),
        kv(
            "extended_info",
            Term::List {
                elements: vec![atom("object_count"), atom("md5sum")],
                tail: Box::new(Term::Nil),
            },
        ),
    ]);
    let rows = [
        Term::Tuple(vec![Term::SmallInteger(1), atom("a")]),
        Term::Tuple(vec![Term::SmallInteger(2), atom("b")]),
    ];
    let md5_bytes = vec![0u8; 16];
    let trailer = end_of_table_trailer(vec![
        Term::Tuple(vec![atom("count"), Term::SmallInteger(2)]),
        Term::Tuple(vec![atom("md5"), Term::Binary(md5_bytes)]),
    ]);
    let bytes = multi_item_file(&header, &[rows[0].clone(), rows[1].clone(), trailer]);
    let snap = parse(&bytes).expect("parses");
    assert_eq!(snap.header().kind, EtsKind::OrderedSet);
    assert_eq!(snap.objects().len(), 2);
    let tr = snap.trailer().expect("trailer present");
    assert_eq!(tr.object_count, Some(2));
    assert_eq!(tr.md5, Some([0u8; 16]));
    assert!(snap.verify_count());
    // The all-zero digest cannot match the real content: verification
    // must reject it rather than treating digest presence as validity.
    assert_eq!(snap.verify_md5(), Some(false));
    assert_eq!(
        snap.header().extended_info,
        vec![EtsExtendedInfo::ObjectCount, EtsExtendedInfo::Md5Sum]
    );
}

#[test]
fn verify_count_false_when_no_trailer() {
    let header = minimal_header_term();
    let bytes = single_item_file(&header);
    let snap = parse(&bytes).expect("parses");
    assert!(!snap.verify_count());
}

#[test]
fn verify_count_false_when_count_mismatch() {
    // Trailer says count=99 but only 1 object.
    let header = Term::Tuple(vec![
        kv("name", atom("t")),
        kv("type", atom("set")),
        kv("protection", atom("protected")),
        kv("named_table", atom("true")),
        kv("keypos", Term::SmallInteger(1)),
        kv("size", Term::SmallInteger(1)),
        kv("major_version", Term::SmallInteger(1)),
        kv("minor_version", Term::SmallInteger(0)),
        kv(
            "extended_info",
            Term::List {
                elements: vec![atom("object_count")],
                tail: Box::new(Term::Nil),
            },
        ),
    ]);
    let row = Term::Tuple(vec![Term::SmallInteger(1), atom("x")]);
    let trailer = end_of_table_trailer(vec![Term::Tuple(vec![
        atom("count"),
        Term::SmallInteger(99),
    ])]);
    let bytes = multi_item_file(&header, &[row, trailer]);
    let snap = parse(&bytes).expect("parses");
    assert!(!snap.verify_count());
}

#[test]
fn extras_round_trip() {
    // Unknown header keys end up in extras (e.g. node, memory from ets:info).
    let header = Term::Tuple(vec![
        kv("name", atom("test_table")),
        kv("type", atom("set")),
        kv("protection", atom("protected")),
        kv("named_table", atom("true")),
        kv("keypos", Term::SmallInteger(1)),
        kv("size", Term::SmallInteger(0)),
        kv("major_version", Term::SmallInteger(1)),
        kv("minor_version", Term::SmallInteger(0)),
        kv("extended_info", Term::Nil),
        // Extra keys: should land in EtsHeader::extras.
        kv("node", atom("nonode@nohost")),
        kv("memory", Term::SmallInteger(42)),
    ]);
    let bytes = single_item_file(&header);
    let snap = parse(&bytes).expect("parses");
    let extras = &snap.header().extras;
    assert_eq!(extras.len(), 2);
    assert_eq!(extras[0].0.as_str(), "node");
    assert_eq!(extras[1].0.as_str(), "memory");
}

#[test]
fn header_must_be_a_tuple() {
    // Header item is an atom, not a tuple.
    let term = atom("not_a_tuple");
    let bytes = single_item_file(&term);
    let err = parse(&bytes).unwrap_err();
    assert!(
        matches!(err, EtsSnapshotError::InvalidHeader { .. }),
        "expected InvalidHeader, got: {err:?}"
    );
}

#[test]
fn header_element_not_a_2_tuple() {
    // Header tuple where one element is a bare atom, not a {k,v} 2-tuple.
    // The parser must reject this with InvalidHeader.
    let header = Term::Tuple(vec![
        kv("name", atom("test_table")),
        // Bare atom instead of a 2-tuple.
        atom("orphan_key"),
        kv("type", atom("set")),
    ]);
    let bytes = single_item_file(&header);
    let err = parse(&bytes).unwrap_err();
    assert!(
        matches!(err, EtsSnapshotError::InvalidHeader { .. }),
        "expected InvalidHeader, got: {err:?}"
    );
}

// ---------------------------------------------------------------------------
// verify_md5 tests
// ---------------------------------------------------------------------------

/// Compute MD5 over a sequence of byte slices (concatenated), replicating
/// OTP's `md5(HeaderBytes ++ Obj1Bytes ++ ...)` formula.
fn md5_of_slices(slices: &[&[u8]]) -> [u8; 16] {
    use md5::{Digest, Md5};
    let mut h = Md5::new();
    for s in slices {
        h.update(s);
    }
    h.finalize().into()
}

#[test]
fn verify_md5_returns_none_when_no_md5_trailer() {
    // A set table with no md5sum in extended_info -- verify_md5 returns None.
    let header = minimal_header_term(); // extended_info = []
    let row = Term::Tuple(vec![Term::SmallInteger(1), atom("x")]);
    let bytes = multi_item_file(&header, &[row]);
    let snap = parse(&bytes).expect("parses");
    assert_eq!(snap.verify_md5(), None, "no md5 trailer -> None");
}

#[test]
fn verify_md5_returns_some_true_for_correct_digest() {
    // Build a snapshot with extended_info=[md5sum] and a correctly computed
    // MD5 over the header + object ETF payloads.
    //
    // We use frame_term() to get the framed bytes, but the MD5 input is just
    // the raw ETF payload (the frame header is NOT part of the hash). We
    // re-encode the terms to get the payload bytes. Because that digest
    // input is our own re-encoding of the same terms the writer frames,
    // this test pins the reader's digest rule, not byte-identity with an
    // independent producer; the OTP-produced fixtures in
    // `ets_oracle::verify_md5_real_fixtures` provide that producer control.
    let header_term = Term::Tuple(vec![
        kv("name", atom("t")),
        kv("type", atom("set")),
        kv("protection", atom("protected")),
        kv("named_table", atom("true")),
        kv("keypos", Term::SmallInteger(1)),
        kv("size", Term::SmallInteger(1)),
        kv("major_version", Term::SmallInteger(1)),
        kv("minor_version", Term::SmallInteger(0)),
        kv(
            "extended_info",
            Term::List {
                elements: vec![atom("md5sum")],
                tail: Box::new(Term::Nil),
            },
        ),
    ]);
    let object_term = Term::Tuple(vec![Term::SmallInteger(1), atom("val")]);

    // ETF-encode each term (with the 131 version prefix) to compute the MD5.
    let header_etf = encode_with_prefix(&header_term);
    let object_etf = encode_with_prefix(&object_term);
    let digest = md5_of_slices(&[&header_etf, &object_etf]);

    // Build the trailer with the correct digest.
    let trailer = end_of_table_trailer(vec![Term::Tuple(vec![
        atom("md5"),
        Term::Binary(digest.to_vec()),
    ])]);

    let bytes = multi_item_file(&header_term, &[object_term, trailer]);
    let snap = parse(&bytes).expect("parses");
    assert_eq!(
        snap.verify_md5(),
        Some(true),
        "correct MD5 must verify as Some(true)"
    );
}

#[test]
fn verify_md5_returns_some_false_for_corrupted_body() {
    // Build a well-formed snapshot with md5sum, then corrupt one payload byte
    // before parsing, so the stored digest no longer matches.
    let header_term = Term::Tuple(vec![
        kv("name", atom("t")),
        kv("type", atom("set")),
        kv("protection", atom("protected")),
        kv("named_table", atom("true")),
        kv("keypos", Term::SmallInteger(1)),
        kv("size", Term::SmallInteger(1)),
        kv("major_version", Term::SmallInteger(1)),
        kv("minor_version", Term::SmallInteger(0)),
        kv(
            "extended_info",
            Term::List {
                elements: vec![atom("md5sum")],
                tail: Box::new(Term::Nil),
            },
        ),
    ]);
    let object_term = Term::Tuple(vec![Term::SmallInteger(1), atom("original")]);

    let header_etf = encode_with_prefix(&header_term);
    let object_etf = encode_with_prefix(&object_term);
    let digest = md5_of_slices(&[&header_etf, &object_etf]);

    let trailer = end_of_table_trailer(vec![Term::Tuple(vec![
        atom("md5"),
        Term::Binary(digest.to_vec()),
    ])]);

    let mut bytes = multi_item_file(&header_term, &[object_term, trailer]);

    // Corrupt the small-integer value byte inside the object's ETF payload
    // (`131 104 2 97 <value> ...`). Flipping it yields another valid
    // SMALL_INTEGER_EXT, so the payload still decodes and parse succeeds
    // with a changed object while the stored digest no longer matches the
    // file bytes.
    let header_frame_len = frame_term(&header_term).len();
    let object_frame_start = 8 + header_frame_len;
    let corrupt_idx = object_frame_start + 8 + 4;
    bytes[corrupt_idx] ^= 0xff;

    let snap = parse(&bytes).expect("corrupted integer payload still decodes");
    assert_eq!(
        snap.verify_md5(),
        Some(false),
        "corrupted body must verify as Some(false)"
    );
}

#[test]
fn verify_md5_returns_some_false_for_wrong_stored_digest() {
    // Build a snapshot with an explicitly wrong stored digest (all zeros) so
    // the mismatch is guaranteed even if the payload happens to decode fine.
    let header_term = Term::Tuple(vec![
        kv("name", atom("t")),
        kv("type", atom("set")),
        kv("protection", atom("protected")),
        kv("named_table", atom("true")),
        kv("keypos", Term::SmallInteger(1)),
        kv("size", Term::SmallInteger(1)),
        kv("major_version", Term::SmallInteger(1)),
        kv("minor_version", Term::SmallInteger(0)),
        kv(
            "extended_info",
            Term::List {
                elements: vec![atom("md5sum")],
                tail: Box::new(Term::Nil),
            },
        ),
    ]);
    let object_term = Term::Tuple(vec![Term::SmallInteger(42), atom("val")]);

    // Stored digest is all zeros -- definitely wrong for any real content.
    let wrong_digest = [0u8; 16];
    let trailer = end_of_table_trailer(vec![Term::Tuple(vec![
        atom("md5"),
        Term::Binary(wrong_digest.to_vec()),
    ])]);

    let bytes = multi_item_file(&header_term, &[object_term, trailer]);
    let snap = parse(&bytes).expect("parses");
    assert_eq!(
        snap.verify_md5(),
        Some(false),
        "wrong stored digest must verify as Some(false)"
    );
}

#[test]
fn trailing_entry_after_trailer_is_rejected() {
    let mut header = minimal_header_term();
    if let Term::Tuple(v) = &mut header {
        v.pop();
        v.push(kv(
            "extended_info",
            Term::List {
                elements: vec![atom("object_count")],
                tail: Box::new(Term::Nil),
            },
        ));
    }
    let row = Term::Tuple(vec![Term::SmallInteger(1), atom("alpha")]);
    let trailer = end_of_table_trailer(vec![Term::Tuple(vec![
        atom("count"),
        Term::SmallInteger(1),
    ])]);
    let trailing_row = Term::Tuple(vec![Term::SmallInteger(2), atom("extra")]);
    let bytes = multi_item_file(&header, &[row, trailer, trailing_row]);
    let err = parse(&bytes).unwrap_err();
    assert!(
        matches!(err, EtsSnapshotError::InvalidTrailer { .. }),
        "expected InvalidTrailer for trailing entry after trailer, got: {err:?}"
    );
}

#[test]
fn trailing_bytes_after_trailer_are_rejected() {
    let header = Term::Tuple(vec![
        kv("name", atom("t")),
        kv("type", atom("set")),
        kv("protection", atom("protected")),
        kv("named_table", atom("true")),
        kv("keypos", Term::SmallInteger(1)),
        kv("size", Term::SmallInteger(0)),
        kv("major_version", Term::SmallInteger(1)),
        kv("minor_version", Term::SmallInteger(0)),
        kv(
            "extended_info",
            Term::List {
                elements: vec![atom("object_count")],
                tail: Box::new(Term::Nil),
            },
        ),
    ]);
    let trailer = end_of_table_trailer(vec![Term::Tuple(vec![
        atom("count"),
        Term::SmallInteger(0),
    ])]);
    let mut bytes = multi_item_file(&header, &[trailer]);
    bytes.extend_from_slice(&[0xff, 0x00, 0xaa]);
    let err = parse(&bytes).unwrap_err();
    assert!(
        matches!(err, EtsSnapshotError::InvalidTrailer { .. }),
        "expected InvalidTrailer for trailing bytes after trailer, got: {err:?}"
    );
}

#[test]
fn trailer_missing_declared_extended_info_fields_is_rejected() {
    let header = Term::Tuple(vec![
        kv("name", atom("t")),
        kv("type", atom("set")),
        kv("protection", atom("protected")),
        kv("named_table", atom("true")),
        kv("keypos", Term::SmallInteger(1)),
        kv("size", Term::SmallInteger(0)),
        kv("major_version", Term::SmallInteger(1)),
        kv("minor_version", Term::SmallInteger(0)),
        kv(
            "extended_info",
            Term::List {
                elements: vec![atom("object_count"), atom("md5sum")],
                tail: Box::new(Term::Nil),
            },
        ),
    ]);
    let only_count = end_of_table_trailer(vec![Term::Tuple(vec![
        atom("count"),
        Term::SmallInteger(0),
    ])]);
    let bytes = multi_item_file(&header, &[only_count]);
    let err = parse(&bytes).unwrap_err();
    assert!(
        matches!(err, EtsSnapshotError::InvalidTrailer { .. }),
        "expected InvalidTrailer when md5 is missing, got: {err:?}"
    );

    let only_md5 = end_of_table_trailer(vec![Term::Tuple(vec![
        atom("md5"),
        Term::Binary(vec![0u8; 16]),
    ])]);
    let bytes = multi_item_file(&header, &[only_md5]);
    let err = parse(&bytes).unwrap_err();
    assert!(
        matches!(err, EtsSnapshotError::InvalidTrailer { .. }),
        "expected InvalidTrailer when count is missing, got: {err:?}"
    );
}

#[test]
fn duplicate_canonical_header_or_trailer_keys_are_rejected() {
    let dup_header = Term::Tuple(vec![
        kv("name", atom("first")),
        kv("name", atom("second")),
        kv("type", atom("set")),
        kv("protection", atom("protected")),
        kv("named_table", atom("true")),
        kv("keypos", Term::SmallInteger(1)),
        kv("size", Term::SmallInteger(0)),
    ]);
    let err = parse(&single_item_file(&dup_header)).unwrap_err();
    assert!(
        matches!(err, EtsSnapshotError::InvalidHeader { .. }),
        "expected InvalidHeader on duplicate header key, got: {err:?}"
    );

    let header = Term::Tuple(vec![
        kv("name", atom("t")),
        kv("type", atom("set")),
        kv("protection", atom("protected")),
        kv("named_table", atom("true")),
        kv("keypos", Term::SmallInteger(1)),
        kv("size", Term::SmallInteger(0)),
        kv(
            "extended_info",
            Term::List {
                elements: vec![atom("object_count")],
                tail: Box::new(Term::Nil),
            },
        ),
    ]);
    let dup_trailer = end_of_table_trailer(vec![
        Term::Tuple(vec![atom("count"), Term::SmallInteger(0)]),
        Term::Tuple(vec![atom("count"), Term::SmallInteger(99)]),
    ]);
    let err = parse(&multi_item_file(&header, &[dup_trailer])).unwrap_err();
    assert!(
        matches!(err, EtsSnapshotError::InvalidTrailer { .. }),
        "expected InvalidTrailer on duplicate trailer key, got: {err:?}"
    );
}
