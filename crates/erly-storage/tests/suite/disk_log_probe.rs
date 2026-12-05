// probe() tests for erly_storage::disk_log.
//
// `disk_log::probe` checks bytes[0..4] == [0x01, 0x02, 0x03, 0x04]
// (?LOGMAGIC from disk_log.hrl:47). The magic identifies the disk_log
// file family, not a single leaf format: ETS snapshot files
// (`crate::ets`) are disk_log halt-logs, so they share the prefix and
// both probes return true for their bytes. Within the fixture corpus
// below no format outside that family collides with the prefix;
// telling family members apart is parse territory.

use erly_storage::disk_log::probe;

// ---------------------------------------------------------------------------
// Own fixtures -- positive cases.
// ---------------------------------------------------------------------------

const HALT_LOG: &[u8] = include_bytes!("../fixtures/disk_log/halt-typical.log");
const MNESIA_DCL: &[u8] = include_bytes!("../fixtures/disk_log/mnesia-dcl-typical.DCL");
const WRAP_SEG1: &[u8] = include_bytes!("../fixtures/disk_log/wrap-typical.1");
const WRAP_SEG2: &[u8] = include_bytes!("../fixtures/disk_log/wrap-typical.2");
const WRAP_SEG3: &[u8] = include_bytes!("../fixtures/disk_log/wrap-typical.3");

#[test]
fn probe_true_for_halt_log() {
    assert!(
        probe(HALT_LOG),
        "probe should return true for halt-typical.log"
    );
}

#[test]
fn probe_true_for_mnesia_dcl() {
    assert!(
        probe(MNESIA_DCL),
        "probe should return true for mnesia-dcl-typical.DCL"
    );
}

#[test]
fn probe_true_for_wrap_seg1() {
    assert!(
        probe(WRAP_SEG1),
        "probe should return true for wrap segment 1"
    );
}

#[test]
fn probe_true_for_wrap_seg2() {
    assert!(
        probe(WRAP_SEG2),
        "probe should return true for wrap segment 2"
    );
}

#[test]
fn probe_true_for_wrap_seg3() {
    assert!(
        probe(WRAP_SEG3),
        "probe should return true for wrap segment 3"
    );
}

// ETS snapshots share the disk_log magic; probe returns true for them too.
const ETS_BYTES: &[u8] = include_bytes!("../fixtures/ets/set-typical/snapshot.ets");

#[test]
fn probe_true_for_ets_snapshot() {
    // ETS snapshots are disk_log halt-logs; both probes return true.
    // Disambiguation is parse territory (see the module comment above).
    assert!(
        probe(ETS_BYTES),
        "disk_log::probe returns true for ETS snapshot bytes (shared magic)"
    );
}

// ---------------------------------------------------------------------------
// Negative cases -- other binary formats.
// ---------------------------------------------------------------------------

const BEAM_BYTES: &[u8] = include_bytes!("../../../erly-symbols/tests/fixtures/test_simple.beam");
const CPROF_BYTES: &[u8] =
    include_bytes!("../../../erly-trace/tests/fixtures/cprof/typical-analyse-1/cprof.etf");
const MSACC_BYTES: &[u8] =
    include_bytes!("../../../erly-trace/tests/fixtures/msacc/typical-data/msacc.etf");
const BOOT_BYTES: &[u8] = include_bytes!("../../../erly-release/tests/fixtures/start.boot");
const DETS_BYTES: &[u8] = include_bytes!("../fixtures/dets/set-typical.dets");
const GLEAM_BYTES: &[u8] =
    include_bytes!("../../../erly-syntax/tests/fixtures/gleam_external.cache");

#[test]
fn probe_false_for_beam_iff() {
    assert!(!probe(BEAM_BYTES));
}

#[test]
fn probe_false_for_cprof_etf() {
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
    assert!(!probe(DETS_BYTES));
}

#[test]
fn probe_false_for_gleam_cache() {
    assert!(!probe(GLEAM_BYTES));
}

#[test]
fn probe_false_for_crash_dump() {
    assert!(!probe(b"=erl_crash_dump:1.0\n"));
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
    assert!(!probe(&[0u8; 32]));
}

#[test]
fn probe_false_for_3_bytes() {
    assert!(!probe(&[0x01, 0x02, 0x03]));
}

#[test]
fn probe_true_for_exact_4_byte_magic() {
    assert!(probe(&[0x01, 0x02, 0x03, 0x04]));
}
