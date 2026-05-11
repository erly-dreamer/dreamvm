// probe() tests for rizer-gleam-cache.
//
// ADR 0018: rizer-gleam-cache::probe decodes the first Cap'n Proto packed
// group and checks:
//   - segment count (word 0 + 1) is 1 or 2
//   - segment 0 word count (word 1) is nonzero and <= bytes.len() * 2 + 16
//
// Cap'n Proto packed encoding: tag byte T where bit i==1 means byte i of
// the decoded 8-byte group is non-zero (present in stream), 0 means zero.
// The first tag covers the two-word message header:
//   word 0 (bytes 0-3 LE): (num_segments - 1)
//   word 1 (bytes 4-7 LE): segment 0 size in 8-byte words

use rizer_gleam_cache::probe;

// ---------------------------------------------------------------------------
// Own fixtures -- positive cases.
// ---------------------------------------------------------------------------

const GLEAM_EXTERNAL: &[u8] = include_bytes!("fixtures/gleam_external.cache");
const GLEAM_INTERNAL: &[u8] = include_bytes!("fixtures/gleam_internal.cache");
const GLEAM_RECORDS: &[u8] = include_bytes!("fixtures/gleam_records.cache");
const GLEAM_STDLIB_OPTION: &[u8] = include_bytes!("fixtures/gleam_stdlib_option.cache");
const GLEAM_STDLIB_RESULT: &[u8] = include_bytes!("fixtures/gleam_stdlib_result.cache");

#[test]
fn probe_true_for_gleam_external() {
    // tag=0x30: word0=0 (1 segment), word1=471 words
    assert!(
        probe(GLEAM_EXTERNAL),
        "probe should return true for gleam_external.cache"
    );
}

#[test]
fn probe_true_for_gleam_internal() {
    // tag=0x30: word0=0 (1 segment), word1=886 words
    assert!(
        probe(GLEAM_INTERNAL),
        "probe should return true for gleam_internal.cache"
    );
}

#[test]
fn probe_true_for_gleam_records() {
    // tag=0x21: word0=1 (2 segments), word1=1024 words
    assert!(
        probe(GLEAM_RECORDS),
        "probe should return true for gleam_records.cache"
    );
}

#[test]
fn probe_true_for_gleam_stdlib_option() {
    assert!(
        probe(GLEAM_STDLIB_OPTION),
        "probe should return true for gleam_stdlib_option.cache"
    );
}

#[test]
fn probe_true_for_gleam_stdlib_result() {
    assert!(
        probe(GLEAM_STDLIB_RESULT),
        "probe should return true for gleam_stdlib_result.cache"
    );
}

// ---------------------------------------------------------------------------
// Negative cases -- other binary formats.
// ---------------------------------------------------------------------------

// BEAM IFF: starts with b"FOR1" (tag=0x46, word0=large, word1=large)
const BEAM_BYTES: &[u8] = include_bytes!("../../rizer-symbols/tests/fixtures/test_simple.beam");

// ETF family: 0x83 version byte (tag=0x83, word0=large or invalid)
const CPROF_BYTES: &[u8] =
    include_bytes!("../../rizer-cprof/tests/fixtures/typical-analyse-1/cprof.etf");
const MSACC_BYTES: &[u8] =
    include_bytes!("../../rizer-msacc/tests/fixtures/typical-data/msacc.etf");
const BOOT_BYTES: &[u8] = include_bytes!("../../rizer-boot-script/tests/fixtures/start.boot");

// DETS: tag=0x00, word1=0 => probe false (zero segment size)
const DETS_BYTES: &[u8] = include_bytes!("../../rizer-dets/tests/fixtures/set-typical.dets");

// disk_log: tag=0x01, word0=2 (>1) => probe false
const DISK_LOG_BYTES: &[u8] =
    include_bytes!("../../rizer-disk-log/tests/fixtures/halt-typical.log");

// ETS snapshot: disk_log magic, tag=0x01
const ETS_BYTES: &[u8] =
    include_bytes!("../../rizer-ets-snapshot/tests/fixtures/set-typical/snapshot.ets");

#[test]
fn probe_false_for_beam_iff() {
    // FOR1: tag=0x46, decoded word0 is very large (>> 1)
    assert!(!probe(BEAM_BYTES));
}

#[test]
fn probe_false_for_cprof_etf() {
    // ETF 0x83: word0 decodes to a large or unexpected value
    assert!(!probe(CPROF_BYTES));
}

#[test]
fn probe_false_for_msacc_etf() {
    assert!(!probe(MSACC_BYTES));
}

#[test]
fn probe_false_for_boot_script() {
    assert!(!probe(BOOT_BYTES));
}

#[test]
fn probe_false_for_dets() {
    // DETS: tag=0x00, word0=0, word1=0 -- fails the nonzero word1 check
    assert!(!probe(DETS_BYTES));
}

#[test]
fn probe_false_for_disk_log() {
    // disk_log: tag=0x01, decoded word0=2 (3 segments) -- fails > 1 check
    assert!(!probe(DISK_LOG_BYTES));
}

#[test]
fn probe_false_for_ets_snapshot() {
    assert!(!probe(ETS_BYTES));
}

// ---------------------------------------------------------------------------
// Edge cases.
// ---------------------------------------------------------------------------

#[test]
fn probe_false_for_empty_bytes() {
    assert!(!probe(b""));
}

#[test]
fn probe_false_for_all_zeros() {
    // tag=0x00: word0=0 (1 seg), word1=0 -- fails nonzero word1 check
    assert!(!probe(&[0u8; 32]));
}

#[test]
fn probe_false_for_segment_count_too_large() {
    // word0 > 1 (3 segments): reject
    // Tag 0x11 (bits 0,4): decoded bytes 0 and 4 are non-zero; rest zero.
    // group = [2, 0, 0, 0, 1, 0, 0, 0] => word0=2, word1=1
    let bytes = [0x11u8, 0x02, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00];
    assert!(!probe(&bytes));
}

#[test]
fn probe_false_for_segment_size_implausibly_large() {
    // word0=0 (1 segment), word1=0xFFFFFFFF => way too large for the file
    // Tag 0x30 (bits 4,5): decoded bytes 4 and 5 are non-zero; rest zero.
    // group = [0,0,0,0, 0xFF, 0xFF, 0, 0] => word1 = 0x0000_FFFF = 65535
    // For a 10-byte file, max_plausible = 10*2+16 = 36 words; 65535 >> 36 => false
    let bytes = [0x30u8, 0xFF, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
    assert!(!probe(&bytes));
}
