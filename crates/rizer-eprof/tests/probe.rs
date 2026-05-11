//! Tests for `rizer_eprof::probe`.
//!
//! Covers: positive (real fixtures, Procs and Total mode), negative
//! (bytes from different format families), and edge cases.

const PROCS_TYPICAL: &[u8] = include_bytes!("fixtures/procs-typical/eprof.log");
const TOTAL_TYPICAL: &[u8] = include_bytes!("fixtures/total-typical/eprof.log");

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
    assert!(rizer_eprof::probe(PROCS_TYPICAL));
}

#[test]
fn probe_returns_true_for_total_mode_fixture() {
    assert!(rizer_eprof::probe(TOTAL_TYPICAL));
}

// ---------------------------------------------------------------------------
// Negative -- different format families
// ---------------------------------------------------------------------------

// Proprietary binary formats added in the ADR 0018 sweep.
const DETS_BYTES: &[u8] = include_bytes!("../../rizer-dets/tests/fixtures/set-typical.dets");
const DISK_LOG_BYTES: &[u8] =
    include_bytes!("../../rizer-disk-log/tests/fixtures/halt-typical.log");
const GLEAM_BYTES: &[u8] =
    include_bytes!("../../rizer-gleam-cache/tests/fixtures/gleam_external.cache");

#[test]
fn probe_returns_false_for_crashdump_bytes() {
    assert!(!rizer_eprof::probe(CRASHDUMP_HEADER));
}

#[test]
fn probe_returns_false_for_etf_bytes() {
    assert!(!rizer_eprof::probe(ETF_HEADER));
}

#[test]
fn probe_returns_false_for_beam_iff_magic() {
    assert!(!rizer_eprof::probe(BEAM_MAGIC));
}

#[test]
fn probe_returns_false_for_dets() {
    assert!(!rizer_eprof::probe(DETS_BYTES));
}

#[test]
fn probe_returns_false_for_disk_log() {
    assert!(!rizer_eprof::probe(DISK_LOG_BYTES));
}

#[test]
fn probe_returns_false_for_gleam_cache() {
    assert!(!rizer_eprof::probe(GLEAM_BYTES));
}

// ---------------------------------------------------------------------------
// Edge
// ---------------------------------------------------------------------------

#[test]
fn probe_returns_false_for_empty_bytes() {
    assert!(!rizer_eprof::probe(b""));
}

#[test]
fn probe_returns_false_for_blank_lines_only() {
    assert!(!rizer_eprof::probe(b"\n\n   \n"));
}

#[test]
fn probe_returns_false_for_invalid_utf8() {
    // 0xFF is not valid UTF-8.
    assert!(!rizer_eprof::probe(&[0xFF, 0xFE]));
}

#[test]
fn probe_returns_false_for_wrong_first_line() {
    assert!(!rizer_eprof::probe(b"not an eprof file\n"));
}
