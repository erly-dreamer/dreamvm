//! Tests for `erly_trace::eprof::probe`.
//!
//! Covers: positive (real fixtures, Procs and Total mode), negative
//! (bytes from different format families), and edge cases.

const PROCS_TYPICAL: &[u8] = include_bytes!("../fixtures/eprof/procs-typical/eprof.log");
const TOTAL_TYPICAL: &[u8] = include_bytes!("../fixtures/eprof/total-typical/eprof.log");

/// ETF version byte 0x83 followed by SMALL_TUPLE_EXT tag 0x68.
const ETF_HEADER: &[u8] = &[0x83, 0x68, 0x02];

/// Bytes of an OTP crash dump sentinel.
const CRASHDUMP_HEADER: &[u8] = b"=erl_crash_dump:0.5\n";

/// IFF BEAM magic.
const BEAM_MAGIC: &[u8] = b"FOR1\x00\x00\x00\x10BEAM";

// ---------------------------------------------------------------------------
// Positive
// ---------------------------------------------------------------------------

#[test]
fn probe_returns_true_for_procs_mode_fixture() {
    assert!(erly_trace::eprof::probe(PROCS_TYPICAL));
}

#[test]
fn probe_returns_true_for_total_mode_fixture() {
    assert!(erly_trace::eprof::probe(TOTAL_TYPICAL));
}

// ---------------------------------------------------------------------------
// Negative -- different format families
// ---------------------------------------------------------------------------

// Proprietary binary formats added in the ADR 0018 sweep.
const DETS_BYTES: &[u8] =
    include_bytes!("../../../erly-storage/tests/fixtures/dets/set-typical.dets");
const DISK_LOG_BYTES: &[u8] =
    include_bytes!("../../../erly-storage/tests/fixtures/disk_log/halt-typical.log");
const GLEAM_BYTES: &[u8] =
    include_bytes!("../../../erly-syntax/tests/fixtures/gleam_external.cache");

#[test]
fn probe_returns_false_for_crashdump_bytes() {
    assert!(!erly_trace::eprof::probe(CRASHDUMP_HEADER));
}

#[test]
fn probe_returns_false_for_etf_bytes() {
    assert!(!erly_trace::eprof::probe(ETF_HEADER));
}

#[test]
fn probe_returns_false_for_beam_iff_magic() {
    assert!(!erly_trace::eprof::probe(BEAM_MAGIC));
}

#[test]
fn probe_returns_false_for_dets() {
    assert!(!erly_trace::eprof::probe(DETS_BYTES));
}

#[test]
fn probe_returns_false_for_disk_log() {
    assert!(!erly_trace::eprof::probe(DISK_LOG_BYTES));
}

#[test]
fn probe_returns_false_for_gleam_cache() {
    assert!(!erly_trace::eprof::probe(GLEAM_BYTES));
}

// ---------------------------------------------------------------------------
// Edge
// ---------------------------------------------------------------------------

#[test]
fn probe_returns_false_for_empty_bytes() {
    assert!(!erly_trace::eprof::probe(b""));
}

#[test]
fn probe_returns_false_for_blank_lines_only() {
    assert!(!erly_trace::eprof::probe(b"\n\n   \n"));
}

#[test]
fn probe_returns_false_for_invalid_utf8() {
    // The first line is a valid eprof process header, so only the
    // whole-slice UTF-8 condition can reject these bytes: 0xFF is not
    // valid UTF-8.
    let mut bytes = b"****** Process <0.84.0>    -- 100.00 % of profiled time ***\n".to_vec();
    bytes.extend_from_slice(&[0xFF, 0xFE]);
    assert!(!erly_trace::eprof::probe(&bytes));
}

#[test]
fn probe_returns_false_for_wrong_first_line() {
    assert!(!erly_trace::eprof::probe(b"not an eprof file\n"));
}
