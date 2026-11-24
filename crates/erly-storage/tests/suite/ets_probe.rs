// probe() tests for erly-ets-snapshot.
//
// ADR 0018: erly-ets-snapshot::probe checks bytes[0..4] == [0x01, 0x02,
// 0x03, 0x04] (?LOGMAGIC from disk_log.hrl:47). ETS snapshots are disk_log
// halt-logs; the magic is shared. Both erly-disk-log::probe and this probe
// return true for ETS snapshot bytes -- the shared-magic case is documented
// and intentional per ADR 0018.

use erly_storage::ets::probe;

// ---------------------------------------------------------------------------
// Own fixtures -- positive cases.
// ---------------------------------------------------------------------------

const ETS_SET: &[u8] = include_bytes!("../fixtures/ets/set-typical/snapshot.ets");
const ETS_BAG: &[u8] = include_bytes!("../fixtures/ets/bag-typical/snapshot.ets");
const ETS_EMPTY: &[u8] = include_bytes!("../fixtures/ets/empty-set/snapshot.ets");
const ETS_NAMED: &[u8] = include_bytes!("../fixtures/ets/named-table/snapshot.ets");
const ETS_ORDERED: &[u8] = include_bytes!("../fixtures/ets/ordered-set-typical/snapshot.ets");

#[test]
fn probe_true_for_set_typical() {
    assert!(
        probe(ETS_SET),
        "probe should return true for set-typical ETS snapshot"
    );
}

#[test]
fn probe_true_for_bag_typical() {
    assert!(
        probe(ETS_BAG),
        "probe should return true for bag-typical ETS snapshot"
    );
}

#[test]
fn probe_true_for_empty_set() {
    assert!(
        probe(ETS_EMPTY),
        "probe should return true for empty-set ETS snapshot"
    );
}

#[test]
fn probe_true_for_named_table() {
    assert!(
        probe(ETS_NAMED),
        "probe should return true for named-table ETS snapshot"
    );
}

#[test]
fn probe_true_for_ordered_set() {
    assert!(
        probe(ETS_ORDERED),
        "probe should return true for ordered-set-typical ETS snapshot"
    );
}

// disk_log halt-logs share the magic; probe returns true for them too.
const HALT_LOG: &[u8] = include_bytes!("../fixtures/disk_log/halt-typical.log");
const MNESIA_DCL: &[u8] =
    include_bytes!("../fixtures/disk_log/mnesia-dcl-typical.DCL");

#[test]
fn probe_true_for_halt_log() {
    // disk_log halt-logs share the magic; shared-magic case per ADR 0018.
    assert!(
        probe(HALT_LOG),
        "ets-snapshot::probe returns true for disk_log halt-log (shared magic)"
    );
}

#[test]
fn probe_true_for_mnesia_dcl() {
    assert!(
        probe(MNESIA_DCL),
        "ets-snapshot::probe returns true for mnesia DCL (shared disk_log magic)"
    );
}

// ---------------------------------------------------------------------------
// Negative cases -- other binary formats.
// ---------------------------------------------------------------------------

const BEAM_BYTES: &[u8] = include_bytes!("../../../erly-symbols/tests/fixtures/test_simple.beam");
const CPROF_BYTES: &[u8] =
    include_bytes!("../../../erly-trace/tests/fixtures/cprof/typical-analyse-1/cprof.etf");
const MSACC_BYTES: &[u8] = include_bytes!("../../../erly-trace/tests/fixtures/msacc/typical-data/msacc.etf");
const BOOT_BYTES: &[u8] = include_bytes!("../../../erly-boot-script/tests/fixtures/start.boot");
const DETS_BYTES: &[u8] = include_bytes!("../fixtures/dets/set-typical.dets");
const GLEAM_BYTES: &[u8] =
    include_bytes!("../../../erly-gleam-cache/tests/fixtures/gleam_external.cache");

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
