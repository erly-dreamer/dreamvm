//! Per-error-variant unit tests using hand-corrupted minimal headers.
//!
//! Each test builds the smallest byte sequence that exercises one
//! `DetsError` variant, then asserts the error matches. Also contains
//! real-fixture and corruption tests for `verify_header_md5`.

use erly_storage::dets::{DetsError, parse, parse_permissive};
use std::fs;
use std::path::PathBuf;

/// A v9 header is 312 bytes; we set every field to the smallest
/// parse-accepted value and then point the trailer at EOF, so the
/// parsed file passes the header, trailer, and digest checks. Tests
/// then mutate one field at a time to exercise specific errors.
fn minimal_header() -> Vec<u8> {
    let mut h = vec![0u8; 312];

    let put_u32 = |buf: &mut [u8], off: usize, v: u32| {
        buf[off..off + 4].copy_from_slice(&v.to_be_bytes());
    };

    // freelist_pos = 0, cookie = MAGIC.
    put_u32(&mut h, 4, 0x00ab_cdef);
    // closed_properly = 1.
    put_u32(&mut h, 8, 1);
    // type = 1 (set).
    put_u32(&mut h, 12, 1);
    // version = 9.
    put_u32(&mut h, 16, 9);
    // m = 0 (hash geometry is not exercised by these error tests).
    put_u32(&mut h, 20, 0);
    // keypos = 1.
    put_u32(&mut h, 28, 1);
    // hash_method = 1 (phash2).
    put_u32(&mut h, 48, 1);
    // next (offset 24) stays 0: zero allocated slots, so the object
    // iterator yields nothing.
    // fl_base = 0 (use default BASE).

    // Append 1024 bytes for SegmentArray Pointers (HEADEND=312, SEGARRSZ*4=1024)
    // so the slice is at least 312+1024 = 1336 bytes; values are zero, meaning
    // every part is unallocated, which is fine when next=0.
    h.resize(h.len() + 1024, 0);

    // Trailer: file_size = total_len - fl_base. fl_base is 0 here.
    let total_len = (h.len() + 4) as u32;
    h.extend(total_len.to_be_bytes());
    h
}

#[test]
fn minimal_header_parses() {
    let bytes = minimal_header();
    let dets = parse(&bytes).expect("parses");
    assert_eq!(dets.header().no_objects, 0);
    assert_eq!(dets.header().keypos, 1);
    assert_eq!(dets.objects().count(), 0);
}

#[test]
fn header_truncated_under_312() {
    let bytes = vec![0u8; 100];
    let err = parse(&bytes).unwrap_err();
    assert!(matches!(err, DetsError::HeaderTruncated { .. }));
}

#[test]
fn trailer_truncated_when_no_trailer_bytes() {
    // Build a 312-byte slice (exactly HEADEND) with valid cookie, type,
    // version, and hash fields so parse_header succeeds, but read_trailer
    // then fails because there are no trailer bytes. parse must surface
    // TrailerTruncated, not HeaderTruncated, so a tool builder can
    // distinguish the two cases.
    let mut bytes = vec![0u8; 312];
    let put_u32 = |buf: &mut [u8], off: usize, v: u32| {
        buf[off..off + 4].copy_from_slice(&v.to_be_bytes());
    };
    put_u32(&mut bytes, 4, 0x00ab_cdef); // cookie = MAGIC
    put_u32(&mut bytes, 8, 1); // closed_properly = 1
    put_u32(&mut bytes, 12, 1); // type = set
    put_u32(&mut bytes, 16, 9); // version = 9
    put_u32(&mut bytes, 48, 1); // hash_method = phash2
    let err = parse(&bytes).unwrap_err();
    assert!(
        matches!(err, DetsError::TrailerTruncated { needed: 316, .. }),
        "expected TrailerTruncated; got: {err:?}"
    );
}

#[test]
fn not_a_dets_file_when_cookie_wrong() {
    let mut bytes = minimal_header();
    // Stomp the cookie.
    bytes[4..8].copy_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
    let err = parse(&bytes).unwrap_err();
    assert!(matches!(err, DetsError::NotADetsFile { cookie } if cookie == 0xdead_beef));
}

#[test]
fn bad_version_when_not_nine() {
    let mut bytes = minimal_header();
    bytes[16..20].copy_from_slice(&8u32.to_be_bytes());
    let err = parse(&bytes).unwrap_err();
    assert!(matches!(err, DetsError::BadVersion { version: 8 }));
}

#[test]
fn invalid_table_type_code() {
    let mut bytes = minimal_header();
    bytes[12..16].copy_from_slice(&42u32.to_be_bytes());
    let err = parse(&bytes).unwrap_err();
    assert!(matches!(err, DetsError::InvalidTableType { code: 42 }));
}

#[test]
fn invalid_hash_method_code() {
    let mut bytes = minimal_header();
    bytes[48..52].copy_from_slice(&7u32.to_be_bytes());
    let err = parse(&bytes).unwrap_err();
    assert!(matches!(err, DetsError::InvalidHashMethod { code: 7 }));
}

#[test]
fn invalid_closed_flag_rejected() {
    let mut bytes = minimal_header();
    // closed_properly = 99 -- neither CLOSED_PROPERLY nor
    // NOT_PROPERLY_CLOSED. OTP returns not_a_dets_file; we surface
    // a dedicated InvalidClosedFlag.
    bytes[8..12].copy_from_slice(&99u32.to_be_bytes());
    let err = parse(&bytes).unwrap_err();
    assert!(matches!(err, DetsError::InvalidClosedFlag { code: 99 }));
    // Permissive parser must reject too -- this is corruption,
    // not an unclosed-file condition.
    let err2 = parse_permissive(&bytes).unwrap_err();
    assert!(matches!(err2, DetsError::InvalidClosedFlag { code: 99 }));
}

#[test]
fn not_closed_when_strict() {
    let mut bytes = minimal_header();
    bytes[8..12].copy_from_slice(&0u32.to_be_bytes());
    let err = parse(&bytes).unwrap_err();
    assert!(matches!(err, DetsError::NotClosed));
}

#[test]
fn permissive_parser_accepts_not_closed() {
    let mut bytes = minimal_header();
    bytes[8..12].copy_from_slice(&0u32.to_be_bytes());
    let dets = parse_permissive(&bytes).expect("permissive parses");
    use erly_storage::dets::ClosedStatus;
    assert_eq!(
        dets.header().closed_properly,
        ClosedStatus::NotProperlyClosed
    );
}

#[test]
fn trailer_mismatch_when_strict() {
    let mut bytes = minimal_header();
    let total = bytes.len();
    // Stomp the trailer to a wrong value.
    bytes[total - 4..].copy_from_slice(&999u32.to_be_bytes());
    let err = parse(&bytes).unwrap_err();
    // The diagnostic fields name the disagreement exactly: declared
    // trailer 999, observed end-of-file, and the fl_base the trailer
    // is measured against (0 here).
    assert!(matches!(
        err,
        DetsError::TrailerMismatch {
            trailer: 999,
            eof,
            fl_base: 0,
        } if eof == total as u64
    ));
}

#[test]
fn permissive_parser_accepts_trailer_mismatch() {
    let mut bytes = minimal_header();
    let total = bytes.len();
    bytes[total - 4..].copy_from_slice(&999u32.to_be_bytes());
    parse_permissive(&bytes).expect("permissive accepts trailer mismatch");
}

// --- verify_header_md5 tests ------------------------------------------------

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/dets")
        .join(name)
}

/// Real-fixture test: load four selected committed v9(c) fixtures and
/// assert that `verify_header_md5()` returns `Ok(())`. The fixtures are
/// committed artifacts captured from real OTP dets files (see the oracle
/// header in `tests/fixtures/dets/dets_oracle.toml` for provenance) and
/// are v9(c): each carries a non-zero MD5 at offset 168, asserted below
/// so the test genuinely exercises the recompute-and-compare path. The
/// two indexed fixtures also carry non-zero digests; the oracle covers
/// them.
#[test]
fn verify_header_md5_real_fixtures_ok() {
    for name in &[
        "set-typical.dets",
        "set-grown.dets",
        "bag-typical.dets",
        "duplicate-bag-typical.dets",
    ] {
        let bytes = fs::read(fixture_path(name)).expect("read fixture");
        let dets = parse(&bytes).expect("parse fixture");
        assert_ne!(
            dets.header().md5,
            [0u8; 16],
            "{name}: premise: fixture must store a non-zero v9(c) digest"
        );
        dets.verify_header_md5()
            .unwrap_or_else(|e| panic!("{name}: expected Ok(()), got {e:?}"));
    }
}

/// OTP grows DETS with linear hashing. During a split round, `m`
/// remains the base modulus while `next = m + n` is the number of
/// allocated slots. The committed fixture has objects in those
/// split slots, so stopping iteration at `m` loses valid rows.
#[test]
fn grown_table_traverses_every_allocated_slot() {
    let bytes = fs::read(fixture_path("set-grown.dets")).expect("read fixture");
    let dets = parse(&bytes).expect("parse fixture");

    assert_eq!(dets.header().m, 512);
    assert_eq!(dets.header().n, 256);
    assert_eq!(dets.header().next, 768);
    assert!(dets.header().next > dets.header().m);

    let objects = dets
        .objects()
        .collect::<Result<Vec<_>, _>>()
        .expect("decode every object");
    assert_eq!(objects.len(), 600);
    assert_eq!(objects.len(), dets.header().no_objects as usize);
}

/// v9(a)/v9(b) acceptance: a header with an all-zero MD5 field must be
/// accepted by `verify_header_md5()` with `Ok(())`. The zero-digest
/// short-circuit itself lives in the implementation
/// (`dets/file.rs::verify_header_md5`, mirroring OTP's `has_md5 = false`
/// gate); this test witnesses the observable acceptance of such files.
/// We use the `minimal_header()` helper, which leaves the MD5 field
/// zeroed.
#[test]
fn verify_header_md5_all_zero_is_noop() {
    let bytes = minimal_header();
    // Confirm the MD5 field is zero in the minimal header (offset 168).
    assert_eq!(
        &bytes[168..184],
        &[0u8; 16],
        "minimal_header md5 field must be zero"
    );
    let dets = parse(&bytes).expect("parse");
    dets.verify_header_md5().expect("all-zero md5 is always Ok");
}

/// Corruption test: corrupt one byte inside the digested span (bytes 12..168)
/// of a real fixture, re-parse with `parse_permissive` (bypassing the trailer
/// check since the md5 field is still present), and assert `verify_header_md5`
/// returns `Err(Md5Mismatch)` with `stored != computed`.
#[test]
fn verify_header_md5_detects_corruption() {
    let mut bytes = fs::read(fixture_path("set-typical.dets")).expect("read fixture");

    // Corrupt a byte at offset 20 (inside the digested span bytes[12..168]).
    let original = bytes[20];
    bytes[20] = original.wrapping_add(1);

    // Use parse_permissive so the corrupted bytes reach the explicit
    // `verify_header_md5()` observation below. The trailer here is
    // still valid, but strict `parse` would reject the file at its own
    // header-digest check (it verifies the MD5 too), so permissive is
    // the only path that surfaces the mismatch through this API.
    let dets = parse_permissive(&bytes).expect("parse with corruption");
    let err = dets
        .verify_header_md5()
        .expect_err("corrupted span must fail md5");
    match err {
        DetsError::Md5Mismatch { stored, computed } => {
            assert_ne!(stored, computed, "stored and computed must differ");
        }
        other => panic!("expected Md5Mismatch, got {other:?}"),
    }
}

// --- parse() mandatory MD5 validation tests ---------------------------------

/// Strict parse must reject a v9(c) file whose MD5 digest region has been
/// corrupted (OTP dets_v9.erl::check_file_header/2 lines 532-534). Flipping
/// one byte in the digested span [12..168] leaves the stored MD5 intact but
/// makes the recomputed digest disagree.
#[test]
fn strict_parse_rejects_md5_mismatch() {
    let mut bytes = fs::read(fixture_path("set-typical.dets")).expect("read fixture");

    // Flip a byte inside the digested span to invalidate the MD5.
    let original = bytes[20];
    bytes[20] = original.wrapping_add(1);

    let err = parse(&bytes).unwrap_err();
    assert!(
        matches!(err, DetsError::Md5Mismatch { .. }),
        "expected Md5Mismatch from strict parse; got: {err:?}"
    );
}

/// Permissive parse must accept the same MD5-corrupted file that strict parse
/// rejects. The caller can then call verify_header_md5() explicitly if needed.
#[test]
fn permissive_parse_accepts_md5_mismatch() {
    let mut bytes = fs::read(fixture_path("set-typical.dets")).expect("read fixture");

    // Same corruption as strict_parse_rejects_md5_mismatch.
    let original = bytes[20];
    bytes[20] = original.wrapping_add(1);

    // permissive parse must succeed despite the corrupt digest.
    let dets = parse_permissive(&bytes).expect("permissive parse must accept MD5-corrupted file");

    // Confirm the underlying digest really is invalid so we know the test
    // exercises the right path.
    assert!(
        matches!(dets.verify_header_md5(), Err(DetsError::Md5Mismatch { .. })),
        "verify_header_md5 must report mismatch after permissive parse"
    );
}

// --- slot-owned collection validation ---------------------------------------

const ACTIVE_STATUS: u32 = 0x1234_5678;
const FREE_STATUS: u32 = 0x03ab_cdef;

fn be_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
}

/// Locate the first slot of `set-typical.dets` that points at an active
/// collection: returns `(slot_size_offset, collection_offset)`. A slot is
/// `[BSize:32, Pointer:32]`, and `BSize` equals the collection's size word.
fn first_active_slot(bytes: &[u8]) -> (usize, usize) {
    for collection in 312..bytes.len().saturating_sub(8) {
        if be_u32(bytes, collection + 4) != ACTIVE_STATUS {
            continue;
        }
        let size = be_u32(bytes, collection);
        let pointer = u32::try_from(collection).expect("fixture offset fits u32");
        for slot in 4..collection {
            if be_u32(bytes, slot) == pointer && be_u32(bytes, slot - 4) == size {
                return (slot - 4, collection);
            }
        }
    }
    panic!("fixture has no slot pointing at an active collection");
}

fn objects_of(bytes: &[u8]) -> Vec<Result<erly_storage::dets::DetsObject, DetsError>> {
    parse(bytes).expect("parse").objects().collect()
}

#[test]
fn slot_size_must_match_the_collection_header() {
    let mut bytes = fs::read(fixture_path("set-typical.dets")).expect("read fixture");
    assert!(objects_of(&bytes).iter().all(Result::is_ok), "premise");
    let (slot, collection) = first_active_slot(&bytes);
    let declared = be_u32(&bytes, collection);

    bytes[slot..slot + 4].copy_from_slice(&(declared + 8).to_be_bytes());

    let results = objects_of(&bytes);
    assert!(
        results.iter().any(|r| matches!(
            r,
            Err(DetsError::CollectionSizeMismatch { slot_size, declared: d, offset })
                if *slot_size == declared + 8
                    && *d == declared
                    && *offset as usize == collection
        )),
        "a slot whose size disagrees with its collection must be refused: {results:?}"
    );
}

#[test]
fn only_a_fully_zero_slot_is_empty() {
    let mut bytes = fs::read(fixture_path("set-typical.dets")).expect("read fixture");
    let baseline = objects_of(&bytes).len();
    let (slot, collection) = first_active_slot(&bytes);
    let declared = be_u32(&bytes, collection);
    let pointer = be_u32(&bytes, slot + 4);

    // (0, 0) is an empty slot: its objects are simply absent.
    bytes[slot..slot + 8].fill(0);
    let emptied = objects_of(&bytes);
    assert!(
        emptied.iter().all(Result::is_ok),
        "(0, 0) is empty: {emptied:?}"
    );
    assert!(emptied.len() < baseline, "the emptied slot yields nothing");

    // (size, 0): a damaged bucket, not an empty one.
    bytes[slot..slot + 4].copy_from_slice(&declared.to_be_bytes());
    let results = objects_of(&bytes);
    assert!(
        results.iter().any(|r| matches!(
            r,
            Err(DetsError::SlotHalfEmpty { size, pointer: 0, offset })
                if *size == declared && *offset as usize == slot
        )),
        "a nonzero size with a zero pointer must be refused: {results:?}"
    );

    // (0, pointer): likewise.
    bytes[slot..slot + 4].fill(0);
    bytes[slot + 4..slot + 8].copy_from_slice(&pointer.to_be_bytes());
    let results = objects_of(&bytes);
    assert!(
        results.iter().any(|r| matches!(
            r,
            Err(DetsError::SlotHalfEmpty { size: 0, pointer: p, offset })
                if *p == pointer && *offset as usize == slot
        )),
        "a zero size with a nonzero pointer must be refused: {results:?}"
    );
}

#[test]
fn unrecognized_collection_status_is_corruption_but_free_is_skipped() {
    let mut bytes = fs::read(fixture_path("set-typical.dets")).expect("read fixture");
    let all = objects_of(&bytes).len();
    let (_, collection) = first_active_slot(&bytes);

    bytes[collection + 4..collection + 8].copy_from_slice(&FREE_STATUS.to_be_bytes());
    let freed = objects_of(&bytes);
    assert!(freed.iter().all(Result::is_ok), "FREE is skipped silently");
    assert!(freed.len() < all, "the freed collection yields no objects");

    bytes[collection + 4..collection + 8].copy_from_slice(&0xdead_beef_u32.to_be_bytes());
    let results = objects_of(&bytes);
    assert!(
        results.iter().any(|r| matches!(
            r,
            Err(DetsError::CollectionStatus { status: 0xdead_beef, offset })
                if *offset as usize == collection
        )),
        "an unrecognized status must not read as a free collection: {results:?}"
    );
}
