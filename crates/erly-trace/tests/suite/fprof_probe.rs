//! Tests for `erly_trace::fprof::probe`.
//!
//! Coverage:
//! - Positive: all four committed fprof fixtures (each opens with fprof's
//!   `{trace_ts, Pid, call, MFA, {cp, _}, TS}` call record) and a synthetic
//!   call record.
//! - Within-family negative: plain generic trace records (no `{cp, _}`
//!   annotation), an Op==1 drop frame, non-tuple bodies, and truncated
//!   bodies.
//! - Outside-family negatives: raw ETF bytes, text, empty, all-zero.

use erly_etf::{Term, encode_with_prefix};
use erly_symbols::{Atom, Pid};
use erly_trace::fprof::probe;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// An Op==1 drop-notification opener (as in a plain trace file that started
/// with a dropped batch) followed by bytes that match fprof's call-record
/// probe in every other position: the drop count equals the body length
/// and the body is an fprof call record. Only the op byte separates it
/// from an fprof opener, so the probe must reach and decide on that byte.
fn drop_opener_before_call_record() -> Vec<u8> {
    let mut v = op0_frame_with_term(&fprof_call_record());
    v[0] = 0x01;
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

/// Encode a term as a complete Op==0 frame (op byte, size, ETF body).
fn op0_frame_with_term(term: &Term) -> Vec<u8> {
    let body = encode_with_prefix(term);
    let mut v = vec![0x00u8];
    v.extend_from_slice(&(body.len() as u32).to_be_bytes());
    v.extend_from_slice(&body);
    v
}

fn pid() -> Term {
    Term::Pid(Pid::new(Atom::known("nonode@nohost"), 1, 0, 1))
}

fn mfa(m: &str, f: &str, a: i64) -> Term {
    Term::Tuple(vec![
        Term::Atom(Atom::known(m)),
        Term::Atom(Atom::known(f)),
        Term::SmallInteger(a as u8),
    ])
}

/// fprof's call record: `{trace_ts, Pid, call, MFA, {cp, Caller}, TS}`.
fn fprof_call_record() -> Term {
    Term::Tuple(vec![
        Term::Atom(Atom::known("trace_ts")),
        pid(),
        Term::Atom(Atom::known("call")),
        mfa("lists", "foreach_1", 2),
        Term::Tuple(vec![
            Term::Atom(Atom::known("cp")),
            mfa("fprof", "trace_on", 3),
        ]),
        Term::Tuple(vec![
            Term::Integer(1779),
            Term::Integer(663676),
            Term::Integer(898453),
        ]),
    ])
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
    // The exception-throw fixture also opens with fprof's call record.
    let fixture = include_bytes!("../fixtures/fprof/exception-throw/fprof.trace");
    assert!(
        probe(fixture),
        "exception-throw fprof fixture should probe true"
    );
}

#[test]
fn positive_gc_and_spawn_fixtures() {
    let gc = include_bytes!("../fixtures/fprof/gc-major-collection/fprof.trace");
    assert!(
        probe(gc),
        "gc-major-collection fprof fixture should probe true"
    );
    let spawn = include_bytes!("../fixtures/fprof/spawn-events/fprof.trace");
    assert!(probe(spawn), "spawn-events fprof fixture should probe true");
}

#[test]
fn positive_synthetic_cp_call_record() {
    let bytes = op0_frame_with_term(&fprof_call_record());
    assert!(probe(&bytes), "fprof call record should probe true");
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
    let drop_bytes = drop_opener_before_call_record();
    assert!(
        !probe(&drop_bytes),
        "Op==1 drop frame should probe FALSE for fprof"
    );
}

#[test]
fn negative_within_family_arity_3() {
    // Op==0 with SMALL_TUPLE_EXT arity=3: too short to be a call record.
    // The truncated body cannot decode, so this is a false negative by
    // contract.
    let bytes = op0_frame(104, &[0x03 /* arity=3 */]);
    assert!(
        !probe(&bytes),
        "Op==0 / SMALL_TUPLE_EXT / arity=3 should probe FALSE for fprof"
    );
}

#[test]
fn negative_within_family_generic_trace_records() {
    // A plain dbg call record ({trace, Pid, call, MFA}, arity 4) and a
    // trace_ts send record (arity 6) carry no {cp, _} annotation; they
    // belong to the generic trace reader.
    let plain_call = Term::Tuple(vec![
        Term::Atom(Atom::known("trace")),
        pid(),
        Term::Atom(Atom::known("call")),
        mfa("lists", "reverse", 1),
    ]);
    let bytes = op0_frame_with_term(&plain_call);
    assert!(!probe(&bytes), "plain call record should probe false");

    let ts_send = Term::Tuple(vec![
        Term::Atom(Atom::known("trace_ts")),
        pid(),
        Term::Atom(Atom::known("send")),
        Term::Atom(Atom::known("hello")),
        pid(),
        Term::Tuple(vec![
            Term::SmallInteger(0),
            Term::SmallInteger(1),
            Term::SmallInteger(2),
        ]),
    ]);
    let bytes = op0_frame_with_term(&ts_send);
    assert!(!probe(&bytes), "plain trace_ts send should probe false");

    // The committed generic corpus is likewise not fprof's claim.
    let fixture = include_bytes!("../fixtures/events/send-recv.trc");
    assert!(
        !probe(fixture),
        "generic send-recv fixture should probe false"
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
    // Spot-check that the two probes disagree on two representative
    // openers: an fprof call record and an Op==1 drop frame. The
    // committed fixtures above cover real captures.
    //
    // Case 1: fprof call record (op=0, {trace_ts, _, call, _, {cp, _}, _}) ->
    //   fprof=true, trace-events=false.
    let fprof_bytes = op0_frame_with_term(&fprof_call_record());
    assert!(
        probe(&fprof_bytes),
        "fprof-shaped bytes: fprof should be true"
    );
    assert!(
        !erly_trace::events::probe(&fprof_bytes),
        "fprof-shaped bytes: trace-events should be false"
    );

    // Case 2: Op==1 bytes -> fprof=false, trace-events=true.
    let drop_bytes = drop_opener_before_call_record();
    assert!(!probe(&drop_bytes), "Op==1 bytes: fprof should be false");
    assert!(
        erly_trace::events::probe(&drop_bytes),
        "Op==1 bytes: trace-events should be true"
    );
}
