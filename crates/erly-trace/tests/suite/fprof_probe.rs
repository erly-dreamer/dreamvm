//! Tests for `erly_trace::fprof::probe`.
//!
//! Coverage:
//! - Positive: real fprof fixture bytes return `true`.
//! - Within-family negative: a trace-events file that opens with an Op==1
//!   drop frame must probe `false` -- fprof always starts with an Op==0 call
//!   record, never a drop notification.
//! - Within-family negative: Op==0 with SMALL_TUPLE_EXT arity < 4 (below
//!   the fprof threshold).
//! - Outside-family negatives: raw ETF bytes, text, empty, all-zero.

use erly_trace::fprof::probe;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Build a minimal Op==1 drop-notification frame (as might appear as the
/// first frame in a plain trace file that started with a dropped batch):
/// [op=0x01] [drop_count_be: 4 bytes]
fn op1_frame(drop_count: u32) -> Vec<u8> {
    let mut v = vec![0x01u8];
    v.extend_from_slice(&drop_count.to_be_bytes());
    v
}

/// Build a minimal Op==0 frame header for the probe (no actual body needed):
/// [op=0x00] [size_be] [ETF_VERSION=0x83] [tag] [extra...]
fn op0_frame(tag: u8, extra: &[u8]) -> Vec<u8> {
    let body_len = 2u32 + extra.len() as u32;
    let mut v = vec![0x00u8];
    v.extend_from_slice(&body_len.to_be_bytes());
    v.push(0x83); // ETF version
    v.push(tag);
    v.extend_from_slice(extra);
    v
}

// ---------------------------------------------------------------------------
// Positive cases
// ---------------------------------------------------------------------------

#[test]
fn positive_prime_fold_fixture() {
    // The prime-fold-typical fixture opens with Op==0 / SMALL_TUPLE_EXT / arity=6,
    // the fprof call-record shape {trace_ts, Pid, call, MFA, {cp,CP}, TS}.
    let fixture = include_bytes!("../fixtures/fprof/prime-fold-typical/fprof.trace");
    assert!(probe(fixture), "prime-fold fprof fixture should probe true");
}

#[test]
fn positive_exception_throw_fixture() {
    // The exception-throw fixture also opens with Op==0 / SMALL_TUPLE_EXT / arity=6.
    let fixture = include_bytes!("../fixtures/fprof/exception-throw/fprof.trace");
    assert!(
        probe(fixture),
        "exception-throw fprof fixture should probe true"
    );
}

#[test]
fn positive_synthetic_arity_4() {
    // Minimum arity that fprof accepts (a plain {trace, Pid, tag, payload}).
    let bytes = op0_frame(104 /* SMALL_TUPLE_EXT */, &[0x04 /* arity=4 */]);
    assert!(
        probe(&bytes),
        "Op==0 / SMALL_TUPLE_EXT / arity=4 should probe true for fprof"
    );
}

// ---------------------------------------------------------------------------
// Within-family negative: plain trace-events files must probe false
// ---------------------------------------------------------------------------

#[test]
fn negative_within_family_op1_drop_frame() {
    // A plain trace file that opens with an Op==1 drop-notification frame.
    // fprof always starts with an Op==0 call record; Op==1 is definitively
    // not an fprof opening. This is the load-bearing negative case per
    // ADR 0018: drop-only files (Op==1 opener) probe true for trace-events,
    // false for fprof.
    let drop_bytes = op1_frame(5);
    assert!(
        !probe(&drop_bytes),
        "Op==1 drop frame should probe FALSE for fprof"
    );
}

#[test]
fn negative_within_family_arity_3() {
    // Op==0 with SMALL_TUPLE_EXT arity=3: below the >= 4 threshold.
    // Not fprof-shaped (too short to be any recognised trace tuple).
    let bytes = op0_frame(104, &[0x03 /* arity=3 */]);
    assert!(
        !probe(&bytes),
        "Op==0 / SMALL_TUPLE_EXT / arity=3 should probe FALSE for fprof"
    );
}

#[test]
fn negative_within_family_non_tuple_tag() {
    // Op==0 with LIST_EXT (108): not a SMALL_TUPLE_EXT at all.
    let bytes = op0_frame(108 /* LIST_EXT */, &[]);
    assert!(
        !probe(&bytes),
        "Op==0 / LIST_EXT should probe FALSE for fprof"
    );
}

// ---------------------------------------------------------------------------
// Outside-family negatives
// ---------------------------------------------------------------------------

// Proprietary binary formats added in the ADR 0018 sweep.
const DETS_BYTES: &[u8] =
    include_bytes!("../../../erly-storage/tests/fixtures/dets/set-typical.dets");
const DISK_LOG_BYTES: &[u8] =
    include_bytes!("../../../erly-storage/tests/fixtures/disk_log/halt-typical.log");
const GLEAM_BYTES: &[u8] =
    include_bytes!("../../../erly-syntax/tests/fixtures/gleam_external.cache");

#[test]
fn probe_false_for_dets() {
    assert!(!probe(DETS_BYTES));
}

#[test]
fn probe_false_for_disk_log() {
    assert!(!probe(DISK_LOG_BYTES));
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
    // All-zero: Op==0 with size=0 (invalid) or Op==0/all-zero.
    // size=0 is rejected; also arity byte is 0, so rejected on arity.
    assert!(!probe(&[0u8; 16]), "all-zero should probe false");
}

#[test]
fn negative_raw_etf_bytes() {
    // Raw ETF file: 0x83 is not a valid Op byte.
    let etf_prefix = [0x83u8, 0x68, 0x06, 0x77]; // version + SMALL_TUPLE_EXT + arity=6
    assert!(!probe(&etf_prefix), "raw ETF bytes should probe false");
}

#[test]
fn negative_text_bytes() {
    let text = b"=erl_crash_dump:1.4\n";
    assert!(!probe(text), "crash dump text should probe false");
}

#[test]
fn negative_too_short() {
    // fprof probe needs at least 8 bytes (op + size(4) + etf_ver + tag + arity).
    let bytes = [0x00u8, 0x00, 0x00, 0x00, 0x07, 0x83, 0x68];
    // Only 7 bytes: missing the arity byte.
    assert!(!probe(&bytes), "7-byte input should probe false");
}

#[test]
fn negative_size_zero() {
    // Op==0 with size=0 is invalid.
    let bytes = [0x00u8, 0x00, 0x00, 0x00, 0x00, 0x83, 0x68, 0x06];
    assert!(!probe(&bytes), "size=0 should probe false");
}

#[test]
fn negative_size_exceeds_cap() {
    // Op==0 with size > 16 MiB should probe false.
    let over: u32 = 16 * 1024 * 1024 + 1;
    let mut bytes = vec![0x00u8];
    bytes.extend_from_slice(&over.to_be_bytes());
    bytes.extend_from_slice(&[0x83, 0x68, 0x06]);
    assert!(!probe(&bytes), "size over 16 MiB should probe false");
}

#[test]
fn negative_wrong_etf_version() {
    // Non-0x83 byte at offset 5.
    let bytes = [0x00u8, 0x00, 0x00, 0x00, 0x10, 0x84, 0x68, 0x06];
    assert!(!probe(&bytes), "wrong ETF version byte should probe false");
}

#[test]
fn negative_mutual_exclusion_with_trace_events() {
    // Verify the symmetry: for every byte sequence that fprof accepts,
    // erly_trace::events::probe rejects, and vice versa.
    //
    // Case 1: fprof-shaped bytes (op=0, SMALL_TUPLE_EXT, arity=6) ->
    //   fprof=true, trace-events=false.
    let fprof_bytes = op0_frame(104, &[0x06]);
    assert!(
        probe(&fprof_bytes),
        "fprof-shaped bytes: fprof should be true"
    );
    assert!(
        !erly_trace::events::probe(&fprof_bytes),
        "fprof-shaped bytes: trace-events should be false"
    );

    // Case 2: Op==1 bytes -> fprof=false, trace-events=true.
    let drop_bytes = op1_frame(3);
    assert!(!probe(&drop_bytes), "Op==1 bytes: fprof should be false");
    assert!(
        erly_trace::events::probe(&drop_bytes),
        "Op==1 bytes: trace-events should be true"
    );
}
