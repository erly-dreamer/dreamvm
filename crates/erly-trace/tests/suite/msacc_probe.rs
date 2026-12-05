// probe() tests for `erly_trace::msacc`.
//
// ADR 0018: `erly_trace::msacc::probe` must return true for msacc bytes and false for
// all other ETF-family formats. This is the load-bearing mutual-exclusion test.
//
// ETF tag constants used in discriminators (erts/emulator/beam/external.h):
//   VERSION_MAGIC     = 131 (0x83)
//   LIST_EXT          = 108 ('l')
//   NIL_EXT           = 106 ('j')
//   MAP_EXT           = 116 ('t')
//   SMALL_TUPLE_EXT   = 104 ('h')

use erly_trace::msacc::probe;

// ---------------------------------------------------------------------------
// Own fixtures -- positive cases.
// ---------------------------------------------------------------------------

const MSACC_DATA: &[u8] = include_bytes!("../fixtures/msacc/typical-data/msacc.etf");
const MSACC_STATS: &[u8] = include_bytes!("../fixtures/msacc/typical-stats/msacc.etf");

#[test]
fn probe_true_for_typical_data() {
    // Top-level is LIST_EXT (108), first element is MAP_EXT (116).
    assert!(
        probe(MSACC_DATA),
        "probe should return true for typical msacc_data output"
    );
}

#[test]
fn probe_true_for_typical_stats() {
    // Same structure as data form; '$type' key value differs but list-of-maps
    // shape is the same.
    assert!(
        probe(MSACC_STATS),
        "probe should return true for typical msacc_stats output"
    );
}

#[test]
fn probe_true_for_empty_list() {
    // An empty msacc capture is NIL_EXT (106), which is a valid empty list.
    let nil_etf = [0x83u8, 106];
    assert!(
        probe(&nil_etf),
        "probe should return true for NIL_EXT (empty msacc list)"
    );
}

// ---------------------------------------------------------------------------
// ETF-family siblings -- negative cases (mutual exclusion, load-bearing).
// ---------------------------------------------------------------------------

const CPROF_TYPICAL: &[u8] = include_bytes!("../fixtures/cprof/typical-analyse-1/cprof.etf");
const CPROF_SINGLE_MODULE: &[u8] = include_bytes!("../fixtures/cprof/single-module/cprof.etf");
const CPROF_EMPTY: &[u8] = include_bytes!("../fixtures/cprof/empty/cprof.etf");
const BOOT_START: &[u8] = include_bytes!("../../../erly-release/tests/fixtures/start.boot");
const BOOT_NO_DOT_ERLANG: &[u8] =
    include_bytes!("../../../erly-release/tests/fixtures/no_dot_erlang.boot");

#[test]
fn probe_false_for_cprof_typical() {
    // cprof top-level is SMALL_TUPLE_EXT (104), not a list.
    assert!(
        !probe(CPROF_TYPICAL),
        "probe must return false for cprof typical bytes (ETF family mutual exclusion)"
    );
}

#[test]
fn probe_false_for_cprof_single_module() {
    assert!(
        !probe(CPROF_SINGLE_MODULE),
        "probe must return false for cprof single-module bytes (ETF family mutual exclusion)"
    );
}

#[test]
fn probe_false_for_cprof_empty() {
    assert!(
        !probe(CPROF_EMPTY),
        "probe must return false for cprof empty bytes (ETF family mutual exclusion)"
    );
}

#[test]
fn probe_false_for_boot_script_start() {
    // boot-script top-level is SMALL_TUPLE_EXT (104), not a list.
    assert!(
        !probe(BOOT_START),
        "probe must return false for boot-script bytes (ETF family mutual exclusion)"
    );
}

#[test]
fn probe_false_for_boot_script_no_dot_erlang() {
    assert!(
        !probe(BOOT_NO_DOT_ERLANG),
        "probe must return false for no_dot_erlang boot-script bytes (ETF family mutual exclusion)"
    );
}

// ---------------------------------------------------------------------------
// Negative cases outside the ETF family.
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
fn probe_false_for_crash_dump_header() {
    assert!(!probe(b"=erl_crash_dump:\n"));
}

#[test]
fn probe_false_for_empty_bytes() {
    assert!(!probe(b""));
}

#[test]
fn probe_false_for_all_zeros() {
    assert!(!probe(&[0u8; 32]));
}

#[test]
fn probe_false_for_wrong_version_byte() {
    // Valid list structure but wrong ETF version prefix.
    assert!(!probe(&[0x84, 108, 0, 0, 0, 1, 116]));
}

#[test]
fn probe_false_for_list_of_non_maps() {
    // LIST_EXT but first element is SMALL_INTEGER_EXT (97), not MAP_EXT (116).
    let bytes = [0x83u8, 108, 0, 0, 0, 1, 97, 42, 106];
    assert!(
        !probe(&bytes),
        "a list of non-maps is not a valid msacc capture"
    );
}

#[test]
fn probe_false_for_small_tuple() {
    // SMALL_TUPLE_EXT -- covers cprof/boot-script territory, not msacc.
    let bytes = [0x83u8, 104, 2, 97, 0, 106];
    assert!(!probe(&bytes));
}

#[test]
fn probe_false_for_op_framed_binary() {
    // Op-framed format (fprof / trace-events): first byte 0x00, not 0x83.
    let bytes = [0x00u8, 0x00, 0x00, 0x00, 0x07, 0x83, 108, 0, 0];
    assert!(!probe(&bytes));
}
