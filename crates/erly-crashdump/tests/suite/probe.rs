//! Tests for `erly_crashdump::probe`.
//!
//! Covers: positive (real fixture), negative (bytes from a different
//! format family), and edge (empty / too short).

const MINIMAL_DUMP: &[u8] = include_bytes!("../fixtures/minimal.dump");

/// A snippet of ETF bytes (ETF version magic 0x83 followed by a
/// SMALL_TUPLE_EXT tag 0x68). These are the opening bytes of an
/// ETF-family file (e.g. erly-cprof output).
const ETF_HEADER: &[u8] = &[0x83, 0x68, 0x02];

/// Opening bytes of an eprof analysis file (column header line).
const EPROF_HEADER: &[u8] = b"FUNCTION   CALLS        %  TIME  [uS / CALLS]\n";

// ---------------------------------------------------------------------------
// Positive
// ---------------------------------------------------------------------------

#[test]
fn probe_returns_true_for_real_crashdump_fixture() {
    assert!(erly_crashdump::probe(MINIMAL_DUMP));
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
fn probe_returns_false_for_dets() {
    assert!(!erly_crashdump::probe(DETS_BYTES));
}

#[test]
fn probe_returns_false_for_disk_log() {
    assert!(!erly_crashdump::probe(DISK_LOG_BYTES));
}

#[test]
fn probe_returns_false_for_gleam_cache() {
    assert!(!erly_crashdump::probe(GLEAM_BYTES));
}

#[test]
fn probe_returns_false_for_etf_bytes() {
    assert!(!erly_crashdump::probe(ETF_HEADER));
}

#[test]
fn probe_returns_false_for_eprof_column_header() {
    assert!(!erly_crashdump::probe(EPROF_HEADER));
}

#[test]
fn probe_returns_false_for_beam_iff_magic() {
    // IFF BEAM magic: FOR1....BEAM
    let beam_magic = b"FOR1\x00\x00\x00\x10BEAM";
    assert!(!erly_crashdump::probe(beam_magic));
}

// ---------------------------------------------------------------------------
// Edge
// ---------------------------------------------------------------------------

#[test]
fn probe_returns_false_for_empty_bytes() {
    assert!(!erly_crashdump::probe(b""));
}

#[test]
fn probe_returns_false_for_prefix_shorter_than_magic() {
    // Only the first 8 bytes of the magic -- not the full sentinel.
    assert!(!erly_crashdump::probe(b"=erl_cra"));
}

#[test]
fn probe_returns_false_for_wrong_sentinel() {
    assert!(!erly_crashdump::probe(b"=erl_crash_dump_WRONG:"));
}
