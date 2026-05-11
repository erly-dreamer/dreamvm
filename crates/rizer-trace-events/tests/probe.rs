//! Tests for `rizer_trace_events::probe`.
//!
//! Coverage:
//! - Positive: Op==1 drop-notification frame (a valid trace-events input).
//! - Positive: Op==0 frame whose ETF body opens with a tuple of arity < 4.
//! - Within-family negative: fprof fixture bytes (Op==0, SMALL_TUPLE_EXT,
//!   arity >= 4) must probe `false` -- that shape belongs to rizer-fprof per
//!   ADR 0018 mutual exclusion.
//! - Outside-family negatives: raw ETF bytes, text, empty, all-zero.

use rizer_trace_events::probe;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Build a minimal Op==0 frame header (no actual body needed for the probe):
/// [op=0x00] [size_be: 4 bytes] [ETF_VERSION=0x83] [tag] [extra...]
fn op0_frame(tag: u8, extra: &[u8]) -> Vec<u8> {
    // size = 2 + extra.len() (version byte + tag byte + extra)
    let body_len = 2u32 + extra.len() as u32;
    let mut v = vec![0x00];
    v.extend_from_slice(&body_len.to_be_bytes());
    v.push(0x83); // ETF version
    v.push(tag);
    v.extend_from_slice(extra);
    v
}

/// Build a minimal Op==1 drop-notification frame:
/// [op=0x01] [drop_count_be: 4 bytes]
fn op1_frame(drop_count: u32) -> Vec<u8> {
    let mut v = vec![0x01];
    v.extend_from_slice(&drop_count.to_be_bytes());
    v
}

// ---------------------------------------------------------------------------
// Positive cases
// ---------------------------------------------------------------------------

#[test]
fn positive_op1_drop_notification() {
    // An Op==1 frame is an unambiguous plain-trace-events frame: fprof always
    // starts with an Op==0 call record, so Op==1 is definitively not fprof.
    let bytes = op1_frame(5);
    assert!(
        probe(&bytes),
        "Op==1 drop frame should probe true for trace-events"
    );
}

#[test]
fn positive_op0_small_tuple_arity_3() {
    // Op==0 with SMALL_TUPLE_EXT (104) and arity 3: below the fprof threshold
    // of 4. trace-events accepts it; fprof rejects it.
    let bytes = op0_frame(104 /* SMALL_TUPLE_EXT */, &[0x03 /* arity=3 */]);
    assert!(
        probe(&bytes),
        "Op==0 / SMALL_TUPLE_EXT / arity=3 should probe true for trace-events"
    );
}

#[test]
fn positive_op0_non_tuple_tag() {
    // Op==0 with LIST_EXT (108): not a tuple at all, so not fprof-shaped.
    let bytes = op0_frame(108 /* LIST_EXT */, &[]);
    assert!(
        probe(&bytes),
        "Op==0 / LIST_EXT should probe true for trace-events"
    );
}

// ---------------------------------------------------------------------------
// Within-family negative: fprof fixture bytes must probe false
// ---------------------------------------------------------------------------

#[test]
fn negative_within_family_fprof_fixture() {
    // The fprof prime-fold fixture opens with Op==0 / SMALL_TUPLE_EXT / arity=6.
    // Per ADR 0018 that shape belongs exclusively to rizer-fprof; trace-events
    // must reject it to maintain mutual exclusion.
    let fixture = include_bytes!("../../rizer-fprof/tests/fixtures/prime-fold-typical/fprof.trace");
    assert!(
        !probe(fixture),
        "fprof fixture (op=0, SMALL_TUPLE_EXT, arity=6) should probe FALSE for trace-events"
    );
}

#[test]
fn negative_within_family_op0_small_tuple_arity_4() {
    // Synthetic Op==0 / SMALL_TUPLE_EXT / arity=4: the lower bound of the fprof
    // threshold. Must probe false (fprof's territory).
    let bytes = op0_frame(104, &[0x04 /* arity=4 */]);
    assert!(
        !probe(&bytes),
        "Op==0 / SMALL_TUPLE_EXT / arity=4 should probe FALSE (fprof shape)"
    );
}

// ---------------------------------------------------------------------------
// Outside-family negatives
// ---------------------------------------------------------------------------

// Proprietary binary formats added in the ADR 0018 sweep.
const DETS_BYTES: &[u8] = include_bytes!("../../rizer-dets/tests/fixtures/set-typical.dets");
const GLEAM_BYTES: &[u8] =
    include_bytes!("../../rizer-gleam-cache/tests/fixtures/gleam_external.cache");

// NOTE: rizer-disk-log bytes are NOT asserted false here. The disk_log segment
// magic [0x01, 0x02, 0x03, 0x04] starts with Op=1, so the trace-events probe
// returns true for disk_log bytes (the size field accepts any u32). This is a
// known probe limitation: consumers run rizer-disk-log::probe first (it fires
// on the 4-byte magic), so disk_log files are never routed to trace-events in
// practice. Narrowing the Op=1 check to exclude the disk_log magic is possible
// but would require hardcoding a non-owned-format constant, which is worse.

#[test]
fn probe_false_for_dets() {
    assert!(!probe(DETS_BYTES));
}

#[test]
fn probe_false_for_gleam_cache() {
    assert!(!probe(GLEAM_BYTES));
}

#[test]
fn negative_empty() {
    assert!(!probe(&[]), "empty should probe false");
}

#[test]
fn negative_all_zero() {
    // All-zero looks like Op==0 with size=0, which is rejected (size must be nonzero).
    assert!(!probe(&[0u8; 16]), "all-zero should probe false");
}

#[test]
fn negative_raw_etf_bytes() {
    // Raw ETF file: starts with 0x83 (ETF version), not an Op byte.
    let etf_prefix = [0x83u8, 0x68, 0x04]; // version + SMALL_TUPLE_EXT + arity=4
    assert!(!probe(&etf_prefix), "raw ETF bytes should probe false");
}

#[test]
fn negative_text_bytes() {
    let text = b"=erl_crash_dump:1.4\n";
    assert!(!probe(text), "crash dump text should probe false");
}

#[test]
fn negative_size_zero() {
    // Op==0 with size=0 is invalid (empty ETF body).
    let bytes = [0x00u8, 0x00, 0x00, 0x00, 0x00, 0x83, 0x70];
    assert!(!probe(&bytes), "Op==0 with size=0 should probe false");
}

#[test]
fn negative_size_exceeds_cap() {
    // Op==0 with size > 16 MiB should probe false.
    let over: u32 = 16 * 1024 * 1024 + 1;
    let mut bytes = vec![0x00u8];
    bytes.extend_from_slice(&over.to_be_bytes());
    bytes.extend_from_slice(&[0x83, 0x68, 0x05]); // valid ETF header
    assert!(!probe(&bytes), "size over 16 MiB should probe false");
}

#[test]
fn negative_truncated_to_4_bytes() {
    // Op==0 needs at least 7 bytes for the probe; 4 bytes is insufficient.
    let bytes = [0x00u8, 0x00, 0x00, 0x00];
    assert!(!probe(&bytes), "4-byte input should probe false");
}

#[test]
fn negative_wrong_etf_version() {
    // Op==0 with a non-0x83 byte at offset 5.
    let bytes = [0x00u8, 0x00, 0x00, 0x00, 0x10, 0x84, 0x68];
    assert!(!probe(&bytes), "wrong ETF version byte should probe false");
}

#[test]
fn negative_unknown_op_byte() {
    // Op==2 is not a valid trace-file op.
    let bytes = [0x02u8, 0x00, 0x00, 0x00, 0x05];
    assert!(!probe(&bytes), "op=2 should probe false");
}
