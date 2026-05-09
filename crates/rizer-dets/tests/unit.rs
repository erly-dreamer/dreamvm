//! Per-error-variant unit tests using hand-corrupted minimal headers.
//!
//! Each test builds the smallest byte sequence that exercises one
//! `DetsError` variant, then asserts the error matches.

use rizer_dets::{DetsError, parse, parse_permissive};

/// A v9 header is 312 bytes; we set every field to the smallest
/// valid value and then point the trailer at EOF so the parsed
/// file would be considered valid in every other respect. Tests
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
    // m = 0 -- no slots, iterator yields nothing.
    put_u32(&mut h, 20, 0);
    // keypos = 1.
    put_u32(&mut h, 28, 1);
    // hash_method = 1 (phash2).
    put_u32(&mut h, 48, 1);
    // fl_base = 0 (use default BASE).

    // Append 1024 bytes for SegmentArray Pointers (HEADEND=312, SEGARRSZ*4=1024)
    // so the slice is at least 312+1024 = 1336 bytes; values are zero, meaning
    // every part is unallocated, which is fine for an m=0 table.
    h.extend(vec![0u8; 1024]);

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
    use rizer_dets::ClosedStatus;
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
    assert!(matches!(err, DetsError::TrailerMismatch { .. }));
}

#[test]
fn permissive_parser_accepts_trailer_mismatch() {
    let mut bytes = minimal_header();
    let total = bytes.len();
    bytes[total - 4..].copy_from_slice(&999u32.to_be_bytes());
    parse_permissive(&bytes).expect("permissive accepts trailer mismatch");
}
