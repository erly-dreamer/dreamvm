//! Per-error-variant unit tests using hand-corrupted minimal blobs.

use erly_etf::Term;
use erly_storage::disk_log::{
    DiskLogError, DiskLogIndex, DiskLogSize, SegmentStatus, parse_index, parse_segment, parse_size,
};

// ---------------------------------------------------------------------------
// MD5 verification helpers and tests
// ---------------------------------------------------------------------------

/// Compute the correct MD5 for a given size word (big-endian u32), matching
/// OTP's `md5(<<Size:32>>)` formula for large entry frames.
fn correct_md5_for_size(size: u32) -> [u8; 16] {
    use md5::{Digest, Md5};
    Md5::digest(size.to_be_bytes()).into()
}

/// Build a valid ETF-encoded binary payload of exactly `total_len` bytes.
///
/// Layout: `<<131, 109, Len:32be, [Len zero bytes]>>` where Len is chosen
/// so that the total encoding length equals `total_len`. Returns `None` when
/// `total_len` is too small to fit the 6-byte prefix (version + tag + length).
///
/// This is the cheapest valid ETF payload we can build at a given size,
/// needed because the iterator bounds-checks size against remaining bytes and
/// the ETF decoder must succeed.
fn etf_binary_payload(total_len: usize) -> Option<Vec<u8>> {
    // 1 (version 131) + 1 (tag 109 = binary) + 4 (length u32be) = 6 byte overhead.
    if total_len < 6 {
        return None;
    }
    let data_len = total_len - 6;
    let mut buf = Vec::with_capacity(total_len);
    buf.push(131); // ETF version tag
    buf.push(109); // binary tag
    buf.extend_from_slice(&(data_len as u32).to_be_bytes());
    buf.extend(std::iter::repeat_n(0u8, data_len));
    Some(buf)
}

/// Build a closed-status disk_log segment file containing a single large
/// entry. The frame layout is `[size:4be][BIGMAGIC:4be][md5:16][payload]`.
/// `md5_bytes` is injected directly so callers can supply correct or wrong digests.
fn segment_with_large_entry(payload: &[u8], md5_bytes: [u8; 16]) -> Vec<u8> {
    let bigmagic: u32 = 1_649_888_321; // BIGMAGICHEAD
    let size = payload.len() as u32;
    // File header: LOGMAGIC + CLOSED.
    let mut file: Vec<u8> = vec![0x01, 0x02, 0x03, 0x04, 0x63, 0x58, 0x4d, 0x0b];
    file.extend_from_slice(&size.to_be_bytes());
    file.extend_from_slice(&bigmagic.to_be_bytes());
    file.extend_from_slice(&md5_bytes);
    file.extend_from_slice(payload);
    file
}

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
fn incomplete_small_frame_ends_the_scan() {
    // Closed-segment header, a small frame declaring 100 bytes when only a
    // complete nil frame follows. OTP's read-only chunker keeps the frame
    // boundary of an incomplete frame, so the bytes inside it are never
    // scanned for frames.
    let mut bytes = segment_header([99, 88, 77, 11]);
    bytes.extend_from_slice(&100u32.to_be_bytes());
    bytes.extend_from_slice(&1_649_888_321u32.to_be_bytes()); // BIGMAGIC
    let nil_etf: &[u8] = &[131, 106];
    bytes.extend_from_slice(&(nil_etf.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&1_649_888_321u32.to_be_bytes());
    bytes.extend_from_slice(nil_etf);

    let seg = parse_segment(&bytes).expect("parses");
    let results: Vec<_> = seg.entries().collect();

    assert_eq!(
        results.len(),
        1,
        "scan must end at the overflow: {results:?}"
    );
    assert!(
        matches!(
            &results[0],
            Err(DiskLogError::EntrySizeOverflow { offset, declared, remaining })
                if *offset == 8 && *declared == 100 && *remaining == 10
        ),
        "item must be EntrySizeOverflow at the broken frame, got: {:?}",
        results[0]
    );
}

/// The legacy magic frames like a small entry and ends the scan the same
/// way when its payload is incomplete.
#[test]
fn incomplete_legacy_frame_ends_the_scan() {
    let mut bytes = segment_header([99, 88, 77, 11]);
    bytes.extend_from_slice(&100u32.to_be_bytes());
    bytes.extend_from_slice(&LEGACY_MAGIC_U32.to_be_bytes());
    let nil_etf: &[u8] = &[131, 106];
    bytes.extend_from_slice(&(nil_etf.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&1_649_888_321u32.to_be_bytes());
    bytes.extend_from_slice(nil_etf);

    let seg = parse_segment(&bytes).expect("parses");
    let results: Vec<_> = seg.entries().collect();

    assert_eq!(
        results.len(),
        1,
        "scan must end at the overflow: {results:?}"
    );
    assert!(
        matches!(
            &results[0],
            Err(DiskLogError::EntrySizeOverflow { offset, declared, .. })
                if *offset == 8 && *declared == 100
        ),
        "item must be EntrySizeOverflow at the legacy frame, got: {:?}",
        results[0]
    );
}

/// OTP's `handle_chunk_ro` large-entry clause (`disk_log_1.erl:276-290`)
/// matches the stored MD5 against `md5(<<Size:32>>)`. On a mismatch
/// (`<<_BadMD5:16/binary, _:1/unit:8, Tail2/binary>>`, line 286) it counts
/// the entry Bad and resumes scanning at `Tail2`, which begins 25 bytes
/// from the entry start (8-byte header + 16-byte MD5 + 1 byte). erly must
/// NOT consume the declared `size`-byte payload as a valid entry: a wrong
/// MD5 means the size word itself is suspect.
#[test]
fn large_entry_wrong_md5_skips_and_resumes_25_bytes_in() {
    // Corrupt large entry: header (8) + wrong MD5 (16), then a 1-byte gap,
    // then a valid small {nil} entry placed exactly 25 bytes from the
    // corrupt entry's start. OTP resumes at byte 25; erly must too.
    //
    // The declared size is MIN_MD5_TERM so the entry takes the large path,
    // but we do NOT supply size bytes of payload -- the wrong MD5 means OTP
    // never trusts the size, advancing only 25 bytes regardless of `size`.
    let bigmagic: u32 = 1_649_888_321;
    let size = MIN_MD5_TERM_U32;
    let mut wrong_md5 = correct_md5_for_size(size);
    wrong_md5[0] ^= 0xff;

    // File header.
    let mut file: Vec<u8> = vec![0x01, 0x02, 0x03, 0x04, 0x63, 0x58, 0x4d, 0x0b];
    let entry_start = file.len() as u64; // 8
    // Corrupt large-entry header + wrong MD5.
    file.extend_from_slice(&size.to_be_bytes()); // 4
    file.extend_from_slice(&bigmagic.to_be_bytes()); // 4
    file.extend_from_slice(&wrong_md5); // 16
    // One filler byte: OTP's clause consumes 8 + 16 + 1 = 25 bytes.
    file.push(0x00);
    let resume_offset = entry_start + 25;
    assert_eq!(file.len() as u64, resume_offset);

    // A valid small {nil} entry the scanner must recover at offset 25.
    let nil_etf: &[u8] = &[131, 106];
    file.extend_from_slice(&(nil_etf.len() as u32).to_be_bytes());
    file.extend_from_slice(&bigmagic.to_be_bytes());
    file.extend_from_slice(nil_etf);

    let seg = parse_segment(&file).expect("valid segment");
    let results: Vec<_> = seg.entries().collect();

    // Exactly two items: the bad-MD5 skip at the corrupt entry's
    // offset, then the recovered trailing entry at the OTP resume
    // offset.
    assert_eq!(
        results.len(),
        2,
        "expected [EntryBadMd5, recovered entry], got: {results:?}"
    );
    let first = &results[0];
    assert!(
        matches!(
            first,
            Err(DiskLogError::EntryBadMd5 { offset, declared })
                if *offset == entry_start && *declared == size
        ),
        "first item must be EntryBadMd5 at entry_start, got: {first:?}"
    );

    // The trailing valid entry must be recovered, proving the cursor
    // resumed at offset 25 rather than skipping past a fabricated
    // size-byte payload.
    let recovered = results[1]
        .as_ref()
        .expect("second item must be the recovered entry");
    assert_eq!(
        recovered.offset, resume_offset,
        "recovered entry must sit at the OTP resume offset (25 bytes in)"
    );
    assert_eq!(
        recovered.term,
        Term::Nil,
        "recovered entry is the nil frame"
    );
    assert_eq!(recovered.payload_size, 2);
}

const MIN_MD5_TERM_U32: u32 = 65_528;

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

/// OTP's `read_index_file/1` returns `{1, 0, 0, 0}` (CurFileNo=1) on
/// any empty or corrupt/unrecognised `.idx` file
/// (`disk_log_1.erl:1262-1268`). Empty bytes and a corrupt blob that
/// doesn't match any recognised format must both fall back to
/// `cur_file: 1`.
#[test]
fn idx_empty_falls_back_to_otp_default_cur_file_1() {
    let idx = parse_index(&[]).expect("parses");
    assert_eq!(idx.version, 0);
    assert_eq!(idx.cur_file, 1);
    assert!(idx.file_counters.is_empty());
}

/// A blob that begins with a zero byte but is too short to match any
/// recognised v1 / v2 pattern also falls back to `cur_file: 1`.
#[test]
fn idx_corrupt_too_short_falls_back_to_otp_default_cur_file_1() {
    // 1-byte blob starting with 0x00: not long enough for v1 (need >=5
    // bytes) and not long enough for v2 (need >=10 bytes).
    let idx = parse_index(&[0x00]).expect("parses");
    assert_eq!(idx.cur_file, 1);
    assert!(idx.file_counters.is_empty());
}

/// OTP's production `parse_index/8` (`disk_log_1.erl:1283-1292`)
/// distinguishes clean EOF from EOF-with-residual:
///
/// ```erlang
/// parse_index(CurF, V, N, B, Fd, CurSz, TotSz, NFiles) ->
///     case file:read(Fd, ?MAX_CHUNK_SIZE) of
///         eof when 0 =:= byte_size(B) ->
///             {CurF, CurSz, TotSz, NFiles};
///         {ok, Bin} -> ...;
///         _ErrorOrEof ->
///             {1, 0, 0, 0}
///     end.
/// ```
///
/// A torn write leaves residual bytes shorter than a full counter
/// (8 for v2, 4 for v1/v0); the `<<Sz:64/Sz:32>>` clauses cannot
/// match, so `B` is non-empty at EOF and OTP discards ALL parsed
/// counters, returning the default `{1, 0, 0, 0}`. erly previously
/// silently dropped the residual and returned the partial counter
/// set as valid -- citing `loop_index/3`, which is the
/// `print_index_file/1` debug helper (`disk_log_1.erl:1414-1421`),
/// NOT the production reader.
#[test]
fn idx_v2_trailing_partial_counter_returns_default() {
    // Valid v2 header + two full 8-byte counters + 3 residual bytes.
    let mut bytes: Vec<u8> = vec![0, 0, 0, 0, 0, 2];
    bytes.extend_from_slice(&3u32.to_be_bytes()); // cur_file = 3
    bytes.extend_from_slice(&7u64.to_be_bytes());
    bytes.extend_from_slice(&8u64.to_be_bytes());
    bytes.extend_from_slice(&[0xaa, 0xbb, 0xcc]); // torn counter

    let idx = parse_index(&bytes).expect("parses");
    assert_eq!(
        idx,
        DiskLogIndex {
            version: 0,
            cur_file: 1,
            file_counters: Vec::new(),
        },
        "v2 .idx with a torn trailing counter must discard all and \
         return the OTP default {{1,0,0,0}}, not the partial set"
    );
}

#[test]
fn idx_v1_trailing_partial_counter_returns_default() {
    // Valid v1 header + two full 4-byte counters + 2 residual bytes.
    let mut bytes: Vec<u8> = vec![0];
    bytes.extend_from_slice(&2u32.to_be_bytes()); // cur_file = 2
    bytes.extend_from_slice(&100u32.to_be_bytes());
    bytes.extend_from_slice(&200u32.to_be_bytes());
    bytes.extend_from_slice(&[0xaa, 0xbb]); // torn counter

    let idx = parse_index(&bytes).expect("parses");
    assert_eq!(
        idx,
        DiskLogIndex {
            version: 0,
            cur_file: 1,
            file_counters: Vec::new(),
        },
        "v1 .idx with a torn trailing counter must return the OTP \
         default {{1,0,0,0}}"
    );
}

/// v0 is read by OTP through `parse_index(CurF, 1, ...)`
/// (`disk_log_1.erl:1260`), i.e. with 32-bit counters, so a torn
/// v0 counter hits the same `{1,0,0,0}` residual fallback.
#[test]
fn idx_v0_trailing_partial_counter_returns_default() {
    // Valid v0 header (CurF byte > 0) + one full 4-byte counter + 1 byte.
    let mut bytes: Vec<u8> = vec![1]; // cur_file = 1
    bytes.extend_from_slice(&50u32.to_be_bytes());
    bytes.push(0xaa); // torn counter

    let idx = parse_index(&bytes).expect("parses");
    assert_eq!(
        idx,
        DiskLogIndex {
            version: 0,
            cur_file: 1,
            file_counters: Vec::new(),
        },
        "v0 .idx with a torn trailing counter must return the OTP \
         default {{1,0,0,0}}"
    );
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

// ---------------------------------------------------------------------------
// Large-entry MD5 verification (inline during iteration)
// ---------------------------------------------------------------------------

// MIN_MD5_TERM = 65528. A payload of this length triggers the large-entry path.
const MIN_MD5_PAYLOAD_LEN: usize = 65528;

#[test]
fn large_entry_correct_md5_parses_and_carries_digest() {
    // Build a large-entry file whose MD5 is the correct md5(<<Size:32>>).
    let payload = etf_binary_payload(MIN_MD5_PAYLOAD_LEN).expect("large enough");
    assert_eq!(payload.len(), MIN_MD5_PAYLOAD_LEN);
    let size = payload.len() as u32;
    let md5_bytes = correct_md5_for_size(size);
    let file = segment_with_large_entry(&payload, md5_bytes);

    let seg = parse_segment(&file).expect("valid segment");
    let entry = seg.entries().next().expect("one entry").expect("entry ok");

    // The scanner verifies the MD5 during iteration; an entry that parses
    // as Ok therefore always carries a digest that matches its size word.
    assert_eq!(
        entry.stored_md5,
        Some(md5_bytes),
        "verified large entry carries its stored MD5"
    );
}

/// A large entry whose stored MD5 does not match `md5(<<Size:32>>)` is
/// rejected during iteration rather than returned as a valid entry: the
/// scanner verifies the digest inline (matching OTP's `handle_chunk_ro`),
/// so the corrupt frame never escapes as `Ok`.
#[test]
fn large_entry_wrong_md5_is_rejected_during_iteration() {
    let payload = etf_binary_payload(MIN_MD5_PAYLOAD_LEN).expect("large enough");
    let size = payload.len() as u32;
    let mut md5_bytes = correct_md5_for_size(size);
    // Flip one bit to corrupt the stored digest.
    md5_bytes[0] ^= 0xff;
    let file = segment_with_large_entry(&payload, md5_bytes);

    let seg = parse_segment(&file).expect("valid segment");
    let first = seg.entries().next().expect("one item");

    assert!(
        matches!(
            first,
            Err(DiskLogError::EntryBadMd5 { declared, .. }) if declared == size
        ),
        "wrong-MD5 large entry must surface EntryBadMd5, got: {first:?}"
    );
}

#[test]
fn small_entry_carries_no_digest() {
    // Build a small entry (size < MIN_MD5_TERM): the Erlang nil term,
    // <<131, 106>> (2 bytes).
    let nil_etf: &[u8] = &[131, 106];
    let bigmagic: u32 = 1_649_888_321;
    let mut file: Vec<u8> = vec![0x01, 0x02, 0x03, 0x04, 0x63, 0x58, 0x4d, 0x0b];
    file.extend_from_slice(&(nil_etf.len() as u32).to_be_bytes());
    file.extend_from_slice(&bigmagic.to_be_bytes());
    file.extend_from_slice(nil_etf);

    let seg = parse_segment(&file).expect("valid segment");
    let entry = seg.entries().next().expect("one entry").expect("entry ok");

    assert!(
        entry.stored_md5.is_none(),
        "small entry must have stored_md5 = None"
    );
}

// ---------------------------------------------------------------------------
// MAX_FILES guard on v1 / v2 .idx (OTP disk_log_1.erl:1248-1269)
// ---------------------------------------------------------------------------

/// Helper: build a minimal v2 .idx with the given cur_file value.
/// Layout: `<<0:8, 0:32, 2:8, CurF:32>>` (no counters needed).
fn v2_idx_bytes(cur_file: u32) -> Vec<u8> {
    let mut bytes: Vec<u8> = vec![0, 0, 0, 0, 0, 2];
    bytes.extend_from_slice(&cur_file.to_be_bytes());
    bytes
}

/// Helper: build a minimal v1 .idx with the given cur_file value.
/// Layout: `<<0:8, CurF:32>>` (no counters needed).
fn v1_idx_bytes(cur_file: u32) -> Vec<u8> {
    let mut bytes: Vec<u8> = vec![0];
    bytes.extend_from_slice(&cur_file.to_be_bytes());
    bytes
}

/// OTP's guard is `0 < CurF, CurF < ?MAX_FILES` at
/// `disk_log_1.erl:1253-1258`. When `CurF >= MAX_FILES` the guard
/// fails and OTP falls through to the v1, then v0, then `{1,0,0,0}`
/// fallback -- it does NOT error. For a v2-shaped buffer with
/// `CurF = 65000` the v1 re-try reads `CurF = 0` (bytes 1-4 are
/// all zero), which also fails its `0 < CurF` guard, so the overall
/// result is the OTP default `{cur_file: 1, file_counters: []}`.
#[test]
fn idx_v2_cur_file_at_max_files_falls_through_to_otp_default() {
    let idx = parse_index(&v2_idx_bytes(65000)).expect("should not error");
    assert_eq!(
        idx,
        DiskLogIndex {
            version: 0,
            cur_file: 1,
            file_counters: Vec::new(),
        },
        "v2 CurF >= MAX_FILES must fall through to the complete OTP default \
         {{1,0,0,0}}, not error"
    );
}

/// v2 with `cur_file == 64999` (== MAX_FILES - 1) is within the guard
/// and parses as v2.
#[test]
fn idx_v2_cur_file_below_max_files_parses() {
    let idx = parse_index(&v2_idx_bytes(64999)).expect("should parse");
    assert_eq!(idx.version, 2);
    assert_eq!(idx.cur_file, 64999);
    assert!(idx.file_counters.is_empty());
}

/// OTP falls through for v1 `CurF >= MAX_FILES` for the same reason
/// as v2: the per-version guard requires `CurF < ?MAX_FILES`. For a
/// v1-shaped buffer with `CurF = 65000` the v0 re-try reads `CurF = 0`
/// (first byte is 0), which also fails its `0 < CurF` guard, so the
/// result is the OTP default.
#[test]
fn idx_v1_cur_file_at_max_files_falls_through_to_otp_default() {
    let idx = parse_index(&v1_idx_bytes(65000)).expect("should not error");
    assert_eq!(
        idx,
        DiskLogIndex {
            version: 0,
            cur_file: 1,
            file_counters: Vec::new(),
        },
        "v1 CurF >= MAX_FILES must fall through to the complete OTP default \
         {{1,0,0,0}}, not error"
    );
}

/// v1 with `cur_file == 64999` (== MAX_FILES - 1) is within the guard
/// and parses as v1.
#[test]
fn idx_v1_cur_file_below_max_files_parses() {
    let idx = parse_index(&v1_idx_bytes(64999)).expect("should parse");
    assert_eq!(idx.version, 1);
    assert_eq!(idx.cur_file, 64999);
    assert!(idx.file_counters.is_empty());
}

// ---------------------------------------------------------------------------
// .siz fallback for unrecognised content (OTP disk_log_1.erl:1453-1462)
// ---------------------------------------------------------------------------

/// OTP's `read_size_file_version/1` (`disk_log_1.erl:1453-1462`) returns
/// `{{0, 0}, ?VERSION}` (max_size=0, max_files=0, version=2) for any
/// unrecognised or absent content via its `_ ->` catch-all. The Rust
/// parser must match that fallback rather than hard-erroring on
/// unrecognised lengths, so that crash-truncated or missing `.siz` files
/// are handled the same way OTP handles them.
#[test]
fn siz_unrecognised_length_returns_otp_default() {
    // 3-byte blob: not 8 (v1) or 13 (v2), so unrecognised.
    let siz = parse_size(&[1, 2, 3]).expect("should not error");
    assert_eq!(
        siz.version, 2,
        "fallback version must be 2 per OTP ?VERSION"
    );
    assert_eq!(siz.max_size, 0, "fallback max_size must be 0");
    assert_eq!(siz.max_files, 0, "fallback max_files must be 0");
}

/// Empty bytes (crash-truncated or missing file read as empty) also
/// return the OTP default, not an error.
#[test]
fn siz_empty_returns_otp_default() {
    let siz = parse_size(&[]).expect("empty .siz must not error");
    assert_eq!(siz.version, 2);
    assert_eq!(siz.max_size, 0);
    assert_eq!(siz.max_files, 0);
}

/// 13-byte blob with wrong version byte (not 0x02) is unrecognised and
/// falls back to the OTP default.
#[test]
fn siz_v2_wrong_version_byte_returns_otp_default() {
    let mut bytes = vec![0x03u8]; // wrong version byte
    bytes.extend_from_slice(&512u64.to_be_bytes());
    bytes.extend_from_slice(&3u32.to_be_bytes());
    let siz = parse_size(&bytes).expect("unrecognised 13-byte .siz must not error");
    assert_eq!(siz.version, 2);
    assert_eq!(siz.max_size, 0);
    assert_eq!(siz.max_files, 0);
}

// ---------------------------------------------------------------------------
// Per-error-variant segment-scanner gaps (OTP disk_log_1.erl:230-310)
// ---------------------------------------------------------------------------

const BIGMAGIC_U32: u32 = 1_649_888_321;
const LEGACY_MAGIC_U32: u32 = 203_500_599;

/// A small-entry frame whose payload bytes do not form a valid ETF
/// term must surface `DiskLogError::Etf { offset, .. }` at the payload
/// offset, and iteration must continue past it (a trailing valid `nil`
/// entry is recovered as `Ok`).
#[test]
fn entry_etf_decode_failure_surfaces_etf_variant() {
    // File header: LOGMAGIC + CLOSED.
    let mut file: Vec<u8> = vec![0x01, 0x02, 0x03, 0x04, 0x63, 0x58, 0x4d, 0x0b];
    let bad_payload: &[u8] = &[0xff, 0xff, 0xff]; // not valid ETF (no 131 version tag)
    let bad_size = bad_payload.len() as u32;
    file.extend_from_slice(&bad_size.to_be_bytes());
    file.extend_from_slice(&BIGMAGIC_U32.to_be_bytes());
    let bad_payload_offset = file.len() as u64;
    file.extend_from_slice(bad_payload);

    // Trailing valid {nil} entry to prove iteration continues.
    let nil_etf: &[u8] = &[131, 106];
    file.extend_from_slice(&(nil_etf.len() as u32).to_be_bytes());
    file.extend_from_slice(&BIGMAGIC_U32.to_be_bytes());
    file.extend_from_slice(nil_etf);

    let seg = parse_segment(&file).expect("valid segment");
    let results: Vec<_> = seg.entries().collect();

    // Exactly two items: the ETF decode error at the bad payload, then
    // the recovered trailing entry.
    assert_eq!(
        results.len(),
        2,
        "expected [Etf error, recovered nil], got: {results:?}"
    );
    let first = &results[0];
    assert!(
        matches!(
            first,
            Err(DiskLogError::Etf { offset, .. }) if *offset == bad_payload_offset
        ),
        "bad ETF payload at offset {bad_payload_offset} must surface Etf, got: {first:?}"
    );

    let trailing_offset = bad_payload_offset + bad_payload.len() as u64;
    let recovered = results[1]
        .as_ref()
        .expect("trailing valid nil entry must be recovered");
    assert_eq!(
        recovered.offset, trailing_offset,
        "recovered entry must sit at the trailing frame's offset"
    );
    assert_eq!(
        recovered.term,
        Term::Nil,
        "recovered entry is the nil frame"
    );
    assert_eq!(recovered.payload_size, nil_etf.len() as u32);
}

/// A large entry whose frame is truncated mid-MD5 (some, but not all,
/// of the 16 MD5 bytes follow the size+magic header) cannot have its
/// digest verified. The scanner must surface
/// `EntrySizeOverflow { remaining, declared, .. }` where `remaining`
/// is the number of bytes actually present after the frame header.
#[test]
fn large_entry_truncated_md5_surfaces_size_overflow() {
    let size = MIN_MD5_TERM_U32;
    let partial_md5: [u8; 7] = [0xaa; 7]; // less than 16 bytes of MD5

    let mut file: Vec<u8> = vec![0x01, 0x02, 0x03, 0x04, 0x63, 0x58, 0x4d, 0x0b];
    let entry_offset = file.len() as u64;
    file.extend_from_slice(&size.to_be_bytes());
    file.extend_from_slice(&BIGMAGIC_U32.to_be_bytes());
    file.extend_from_slice(&partial_md5);

    let seg = parse_segment(&file).expect("valid segment");
    let first = seg.entries().next().expect("one item");

    assert!(
        matches!(
            first,
            Err(DiskLogError::EntrySizeOverflow { offset, declared, remaining })
                if offset == entry_offset
                    && declared == size
                    && remaining == partial_md5.len() as u64
        ),
        "truncated MD5 must surface EntrySizeOverflow with remaining = {}, got: {first:?}",
        partial_md5.len(),
    );
}

/// A large entry with a fully-present valid MD5 but a truncated
/// payload (fewer than `size` bytes follow) must surface
/// `EntrySizeOverflow { declared: MIN_MD5_TERM, .. }`.
#[test]
fn large_entry_truncated_payload_after_valid_md5_surfaces_size_overflow() {
    let size = MIN_MD5_TERM_U32;
    let md5_bytes = correct_md5_for_size(size);
    // Provide only a handful of payload bytes -- far fewer than `size`.
    let payload_present: [u8; 4] = [0; 4];

    let mut file: Vec<u8> = vec![0x01, 0x02, 0x03, 0x04, 0x63, 0x58, 0x4d, 0x0b];
    let entry_offset = file.len() as u64;
    file.extend_from_slice(&size.to_be_bytes());
    file.extend_from_slice(&BIGMAGIC_U32.to_be_bytes());
    file.extend_from_slice(&md5_bytes);
    file.extend_from_slice(&payload_present);

    let seg = parse_segment(&file).expect("valid segment");
    let first = seg.entries().next().expect("one item");

    assert!(
        matches!(
            first,
            Err(DiskLogError::EntrySizeOverflow { offset, declared, remaining })
                if offset == entry_offset
                    && declared == MIN_MD5_TERM_U32
                    && remaining == payload_present.len() as u64
        ),
        "truncated payload after valid MD5 must surface EntrySizeOverflow, got: {first:?}"
    );
}

/// OTP's `handle_chunk_ro` (`disk_log_1.erl:286-290`) advances 25 bytes on
/// a wrong MD5 only when at least one byte follows the MD5
/// (`<<_BadMD5:16/binary, _:1/unit:8, Tail2/binary>>`). When nothing
/// follows the MD5 the catch-all clause keeps the frame boundary: the
/// entry is a truncated tail and the scan ends. The only item is
/// `EntryBadMd5` at the entry offset; the untrustworthy size word is never
/// used to consume payload.
#[test]
fn large_entry_wrong_md5_at_tail_ends_the_scan() {
    let size = MIN_MD5_TERM_U32;
    let mut wrong_md5 = correct_md5_for_size(size);
    wrong_md5[0] ^= 0xff;

    let mut file: Vec<u8> = vec![0x01, 0x02, 0x03, 0x04, 0x63, 0x58, 0x4d, 0x0b];
    let entry_offset = file.len() as u64;
    file.extend_from_slice(&size.to_be_bytes()); // 4
    file.extend_from_slice(&BIGMAGIC_U32.to_be_bytes()); // 4
    file.extend_from_slice(&wrong_md5); // 16
    // No trailing byte -- file ends exactly at entry_offset + 24.
    assert_eq!(file.len() as u64, entry_offset + 24);

    let seg = parse_segment(&file).expect("valid segment");
    let results: Vec<_> = seg.entries().collect();

    assert_eq!(
        results.len(),
        1,
        "scan must end at the bad MD5: {results:?}"
    );
    assert!(
        matches!(
            &results[0],
            Err(DiskLogError::EntryBadMd5 { offset, declared })
                if *offset == entry_offset && *declared == size
        ),
        "item must be EntryBadMd5 at entry_offset, got: {:?}",
        results[0]
    );
}

/// `segment.rs:132-135` documents that legacy-magic frames are parsed
/// as small entries "no MD5 regardless of size" -- pre-2a OTP predates
/// the MD5 trailer. Verify both a small legacy entry and a large
/// legacy entry (size >= MIN_MD5_TERM) parse as `Ok` with
/// `stored_md5 = None`.
#[test]
fn legacy_magic_entry_parses_with_no_md5_regardless_of_size() {
    // --- Sub-case A: small legacy entry (size < MIN_MD5_TERM). ---
    let small_payload = etf_binary_payload(32).expect("large enough");
    let small_size = small_payload.len() as u32;
    let mut file: Vec<u8> = vec![0x01, 0x02, 0x03, 0x04, 0x63, 0x58, 0x4d, 0x0b];
    file.extend_from_slice(&small_size.to_be_bytes());
    file.extend_from_slice(&LEGACY_MAGIC_U32.to_be_bytes());
    file.extend_from_slice(&small_payload);

    let seg = parse_segment(&file).expect("valid segment");
    let entry = seg
        .entries()
        .next()
        .expect("one entry")
        .expect("legacy-magic small entry must parse Ok");
    assert!(
        entry.stored_md5.is_none(),
        "small legacy entry must have stored_md5 = None"
    );
    assert_eq!(entry.payload_size, small_size);

    // --- Sub-case B: large-size legacy entry (size >= MIN_MD5_TERM). ---
    // No MD5 follows the frame header even though `size >= MIN_MD5_TERM`,
    // proving the legacy arm bypasses the MD5 path entirely.
    let large_payload = etf_binary_payload(MIN_MD5_PAYLOAD_LEN).expect("large enough");
    let large_size = large_payload.len() as u32;
    let mut file_b: Vec<u8> = vec![0x01, 0x02, 0x03, 0x04, 0x63, 0x58, 0x4d, 0x0b];
    file_b.extend_from_slice(&large_size.to_be_bytes());
    file_b.extend_from_slice(&LEGACY_MAGIC_U32.to_be_bytes());
    file_b.extend_from_slice(&large_payload);

    let seg_b = parse_segment(&file_b).expect("valid segment");
    let entry_b = seg_b
        .entries()
        .next()
        .expect("one entry")
        .expect("legacy-magic large-size entry must parse Ok");
    assert!(
        entry_b.stored_md5.is_none(),
        "large-size legacy entry must have stored_md5 = None (no MD5 \
         regardless of size, per segment.rs:132-135)"
    );
    assert_eq!(entry_b.payload_size, large_size);
}

// ---------------------------------------------------------------------------
// Frame extents at the end of a segment
// ---------------------------------------------------------------------------

const BIGMAGIC_WORD: u32 = 1_649_888_321;

fn closed_segment_with_nil_frame() -> Vec<u8> {
    let mut bytes = segment_header([99, 88, 77, 11]);
    let nil_etf: &[u8] = &[131, 106];
    bytes.extend_from_slice(&(nil_etf.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&BIGMAGIC_WORD.to_be_bytes());
    bytes.extend_from_slice(nil_etf);
    bytes
}

/// A clean end has nothing after the last frame; one to seven stray bytes are
/// an unfinished frame header, which OTP's read-only scan counts as bad.
#[test]
fn partial_frame_header_at_the_end_is_not_a_clean_end() {
    let clean = closed_segment_with_nil_frame();
    let parsed = parse_segment(&clean).expect("parses");
    assert!(parsed.entries().all(|item| item.is_ok()), "premise");

    for stray in 1..8usize {
        let mut bytes = clean.clone();
        let offset = bytes.len() as u64;
        bytes.extend(std::iter::repeat_n(0u8, stray));
        let seg = parse_segment(&bytes).expect("parses");
        let items: Vec<_> = seg.entries().collect();
        assert_eq!(items.len(), 2, "{stray} stray byte(s): {items:?}");
        assert!(items[0].is_ok());
        assert!(
            matches!(
                &items[1],
                Err(DiskLogError::EntryHeaderTruncated { offset: o, remaining })
                    if *o == offset && *remaining == stray as u64
            ),
            "{stray} stray byte(s) must surface as an unfinished header: {:?}",
            items[1]
        );
    }
}

/// The tail of a bad-magic walk was already reported; it is not reported again.
#[test]
fn bad_magic_walk_does_not_double_report_the_short_tail() {
    let mut bytes = segment_header([99, 88, 77, 11]);
    bytes.extend_from_slice(&[0xee; 9]);
    let seg = parse_segment(&bytes).expect("parses");
    let items: Vec<_> = seg.entries().collect();
    assert_eq!(
        items.len(),
        2,
        "two 8-byte windows fit in 9 bytes: {items:?}"
    );
    assert!(
        items
            .iter()
            .all(|item| matches!(item, Err(DiskLogError::EntryBadMagic { .. }))),
        "{items:?}"
    );
}

/// A large frame whose size word is MD5-verified but whose payload is cut
/// short is a truncated final entry. Its partial payload holds no frames to
/// resynchronize on, even when it contains bytes that look like one.
#[test]
fn incomplete_verified_large_payload_ends_the_scan() {
    let size = MIN_MD5_TERM_U32;
    let mut file: Vec<u8> = segment_header([6, 7, 8, 9]);
    let entry_offset = file.len() as u64;
    file.extend_from_slice(&size.to_be_bytes());
    file.extend_from_slice(&BIGMAGIC_WORD.to_be_bytes());
    file.extend_from_slice(&correct_md5_for_size(size));
    // A complete small frame inside the unfinished payload.
    let nil_etf: &[u8] = &[131, 106];
    file.extend_from_slice(&(nil_etf.len() as u32).to_be_bytes());
    file.extend_from_slice(&BIGMAGIC_WORD.to_be_bytes());
    file.extend_from_slice(nil_etf);

    let seg = parse_segment(&file).expect("parses");
    let items: Vec<_> = seg.entries().collect();

    assert_eq!(items.len(), 1, "scan must end at the overflow: {items:?}");
    assert!(matches!(
        &items[0],
        Err(DiskLogError::EntrySizeOverflow { offset, declared, .. })
            if *offset == entry_offset && *declared == size
    ));
}

/// A large frame whose 16-byte digest is only partly present is a truncated
/// tail. A complete small frame inside the partial digest bytes is not
/// scanned.
#[test]
fn incomplete_large_digest_ends_the_scan() {
    let size = MIN_MD5_TERM_U32;
    let mut file: Vec<u8> = segment_header([6, 7, 8, 9]);
    let entry_offset = file.len() as u64;
    file.extend_from_slice(&size.to_be_bytes());
    file.extend_from_slice(&BIGMAGIC_WORD.to_be_bytes());
    // Fewer than 16 digest bytes, shaped like a complete nil frame.
    let nil_etf: &[u8] = &[131, 106];
    file.extend_from_slice(&(nil_etf.len() as u32).to_be_bytes());
    file.extend_from_slice(&BIGMAGIC_WORD.to_be_bytes());
    file.extend_from_slice(nil_etf);
    assert!(file.len() < entry_offset as usize + 8 + 16);

    let seg = parse_segment(&file).expect("parses");
    let items: Vec<_> = seg.entries().collect();

    assert_eq!(items.len(), 1, "scan must end at the overflow: {items:?}");
    assert!(matches!(
        &items[0],
        Err(DiskLogError::EntrySizeOverflow { offset, declared, .. })
            if *offset == entry_offset && *declared == size
    ));
}
