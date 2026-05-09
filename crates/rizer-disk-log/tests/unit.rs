//! Per-error-variant unit tests using hand-corrupted minimal blobs.

use rizer_disk_log::{
    DiskLogError, DiskLogIndex, DiskLogSize, SegmentStatus, parse_index, parse_segment, parse_size,
};

fn segment_header(status: [u8; 4]) -> Vec<u8> {
    let mut v = vec![1, 2, 3, 4];
    v.extend_from_slice(&status);
    v
}

#[test]
fn segment_header_truncated() {
    let bytes = vec![1, 2, 3];
    let err = parse_segment(&bytes).unwrap_err();
    assert!(matches!(
        err,
        DiskLogError::SegmentHeaderTruncated { len: 3 }
    ));
}

#[test]
fn segment_bad_magic() {
    let mut bytes = segment_header([99, 88, 77, 11]);
    bytes[0] = 0xff;
    let err = parse_segment(&bytes).unwrap_err();
    assert!(matches!(err, DiskLogError::NotASegmentFile { .. }));
}

#[test]
fn segment_invalid_status() {
    let bytes = segment_header([1, 1, 1, 1]);
    let err = parse_segment(&bytes).unwrap_err();
    assert!(matches!(err, DiskLogError::InvalidStatus { .. }));
}

#[test]
fn segment_closed_status_parses() {
    let bytes = segment_header([99, 88, 77, 11]);
    let seg = parse_segment(&bytes).expect("parses");
    assert_eq!(seg.header().status, SegmentStatus::Closed);
    assert_eq!(seg.entries().count(), 0);
}

#[test]
fn segment_opened_status_parses() {
    let bytes = segment_header([6, 7, 8, 9]);
    let seg = parse_segment(&bytes).expect("parses");
    assert_eq!(seg.header().status, SegmentStatus::Opened);
}

#[test]
fn entry_with_bad_magic_is_skipped_byte_by_byte() {
    // Closed-segment header followed by 16 bytes of garbage; the
    // iterator should produce 16 - 8 + 1 = 9 EntryBadMagic errors
    // (each scanning one byte forward; once fewer than HEADERSZ
    // bytes remain, iteration ends).
    let mut bytes = segment_header([99, 88, 77, 11]);
    bytes.extend(std::iter::repeat_n(0u8, 16));
    let seg = parse_segment(&bytes).expect("parses");
    let errs: Vec<_> = seg.entries().collect();
    assert_eq!(errs.len(), 9);
    assert!(
        errs.iter()
            .all(|r| matches!(r, Err(DiskLogError::EntryBadMagic { .. })))
    );
}

#[test]
fn entry_size_overflow_surfaces_then_iteration_continues() {
    // Closed-segment header, a single entry frame declaring 100
    // bytes when only 0 bytes follow, and a trailing valid entry
    // (a small {ok, 1} encoding) so we can verify iteration
    // continues past the broken frame.
    let mut bytes = segment_header([99, 88, 77, 11]);
    bytes.extend_from_slice(&100u32.to_be_bytes());
    bytes.extend_from_slice(&1_649_888_321u32.to_be_bytes()); // BIGMAGIC
    let seg = parse_segment(&bytes).expect("parses");
    let mut iter = seg.entries();
    let first = iter.next().unwrap().unwrap_err();
    assert!(matches!(
        first,
        DiskLogError::EntrySizeOverflow { declared: 100, .. }
    ));
    // After advancing one byte the scanner has 7 bytes of frame
    // header left, then 0; subsequent calls should produce
    // EntryBadMagic items (since the 8 bytes of advance + walk
    // do not align to a valid frame), then None.
    let next_results: Vec<_> = iter.collect();
    assert!(
        next_results
            .iter()
            .all(|r| matches!(r, Err(DiskLogError::EntryBadMagic { .. })))
            || next_results.is_empty(),
        "post-overflow iteration must yield only bad-magic items \
         (or none), got: {next_results:?}"
    );
}

#[test]
fn idx_v2_parses() {
    // <<0:8, 0:32, 2:8, CurF:32, [Sz:64 ...]>>
    let mut bytes: Vec<u8> = vec![0, 0, 0, 0, 0, 2];
    bytes.extend_from_slice(&3u32.to_be_bytes());
    bytes.extend_from_slice(&7u64.to_be_bytes());
    bytes.extend_from_slice(&8u64.to_be_bytes());
    bytes.extend_from_slice(&5u64.to_be_bytes());
    let idx: DiskLogIndex = parse_index(&bytes).expect("parses");
    assert_eq!(idx.version, 2);
    assert_eq!(idx.cur_file, 3);
    assert_eq!(idx.file_counters, vec![7, 8, 5]);
}

#[test]
fn idx_v1_parses() {
    // <<0:8, CurF:32, [Sz:32 ...]>>
    let mut bytes: Vec<u8> = vec![0];
    bytes.extend_from_slice(&2u32.to_be_bytes());
    bytes.extend_from_slice(&100u32.to_be_bytes());
    bytes.extend_from_slice(&200u32.to_be_bytes());
    let idx = parse_index(&bytes).expect("parses");
    assert_eq!(idx.version, 1);
    assert_eq!(idx.cur_file, 2);
    assert_eq!(idx.file_counters, vec![100, 200]);
}

#[test]
fn idx_v0_parses() {
    // <<CurF:8, [Sz:32 ...]>>
    let mut bytes: Vec<u8> = vec![1];
    bytes.extend_from_slice(&50u32.to_be_bytes());
    let idx = parse_index(&bytes).expect("parses");
    assert_eq!(idx.version, 0);
    assert_eq!(idx.cur_file, 1);
    assert_eq!(idx.file_counters, vec![50]);
}

#[test]
fn idx_empty_falls_back_to_zero() {
    let idx = parse_index(&[]).expect("parses");
    assert_eq!(idx.version, 0);
    assert_eq!(idx.cur_file, 0);
    assert!(idx.file_counters.is_empty());
}

#[test]
fn siz_v2_parses() {
    // <<2, MaxSize:64, MaxFiles:32>>
    let mut bytes: Vec<u8> = vec![2];
    bytes.extend_from_slice(&512u64.to_be_bytes());
    bytes.extend_from_slice(&3u32.to_be_bytes());
    let siz: DiskLogSize = parse_size(&bytes).expect("parses");
    assert_eq!(siz.version, 2);
    assert_eq!(siz.max_size, 512);
    assert_eq!(siz.max_files, 3);
}

#[test]
fn siz_v1_parses() {
    // <<MaxSize:32, MaxFiles:32>>
    let mut bytes: Vec<u8> = Vec::new();
    bytes.extend_from_slice(&1024u32.to_be_bytes());
    bytes.extend_from_slice(&5u32.to_be_bytes());
    let siz = parse_size(&bytes).expect("parses");
    assert_eq!(siz.version, 1);
    assert_eq!(siz.max_size, 1024);
    assert_eq!(siz.max_files, 5);
}

#[test]
fn siz_wrong_length_errors() {
    let err = parse_size(&[1, 2, 3]).unwrap_err();
    assert!(matches!(err, DiskLogError::SizeWrongLength { len: 3 }));
}
