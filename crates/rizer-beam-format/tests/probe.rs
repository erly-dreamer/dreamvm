//! Tests for `rizer_beam_format::probe`.
//!
//! Covers: positive (real fixture), negative (bytes from different
//! format families), and edge cases.

const ELIXIR_SIMPLE_BEAM: &[u8] = include_bytes!("fixtures/elixir_simple.beam");

/// ETF version byte 0x83 followed by SMALL_TUPLE_EXT tag 0x68.
/// These are the opening bytes of an ETF-family file (e.g. rizer-cprof
/// output).
const ETF_HEADER: &[u8] = &[0x83, 0x68, 0x02];

/// Opening bytes of an OTP crash dump.
const CRASHDUMP_HEADER: &[u8] = b"=erl_crash_dump:0.5\n";

/// Opening bytes of an eprof analysis file (column header, Total mode).
const EPROF_HEADER: &[u8] = b"FUNCTION   CALLS        %  TIME  [uS / CALLS]\n";

// ---------------------------------------------------------------------------
// Positive
// ---------------------------------------------------------------------------

#[test]
fn probe_returns_true_for_real_beam_fixture() {
    assert!(rizer_beam_format::probe(ELIXIR_SIMPLE_BEAM));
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
fn probe_returns_false_for_dets() {
    assert!(!rizer_beam_format::probe(DETS_BYTES));
}

#[test]
fn probe_returns_false_for_disk_log() {
    assert!(!rizer_beam_format::probe(DISK_LOG_BYTES));
}

#[test]
fn probe_returns_false_for_gleam_cache() {
    assert!(!rizer_beam_format::probe(GLEAM_BYTES));
}

#[test]
fn probe_returns_false_for_etf_bytes() {
    assert!(!rizer_beam_format::probe(ETF_HEADER));
}

#[test]
fn probe_returns_false_for_crashdump_bytes() {
    assert!(!rizer_beam_format::probe(CRASHDUMP_HEADER));
}

#[test]
fn probe_returns_false_for_eprof_bytes() {
    assert!(!rizer_beam_format::probe(EPROF_HEADER));
}

#[test]
fn probe_returns_false_for_wrong_form_magic() {
    // Correct BEAM tag at 8-11 but wrong form magic at 0-3.
    let bad_form = b"NOPE\x00\x00\x00\x10BEAM";
    assert!(!rizer_beam_format::probe(bad_form));
}

#[test]
fn probe_returns_false_for_wrong_type_tag() {
    // Correct FOR1 at 0-3 but wrong type tag at 8-11.
    let bad_type = b"FOR1\x00\x00\x00\x10NOPE";
    assert!(!rizer_beam_format::probe(bad_type));
}

// ---------------------------------------------------------------------------
// Edge
// ---------------------------------------------------------------------------

#[test]
fn probe_returns_false_for_empty_bytes() {
    assert!(!rizer_beam_format::probe(b""));
}

#[test]
fn probe_returns_false_for_eleven_bytes() {
    // One byte short of the minimum 12-byte probe length.
    assert!(!rizer_beam_format::probe(b"FOR1\x00\x00\x00\x10BEA"));
}

#[test]
fn probe_returns_true_for_exact_twelve_byte_magic() {
    // Minimum valid probe input: exactly the two magic fields.
    assert!(rizer_beam_format::probe(b"FOR1\x00\x00\x00\x04BEAM"));
}
