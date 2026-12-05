// probe() tests for `erly_trace::cprof`.
//
// ADR 0018: `erly_trace::cprof::probe` must return true for cprof bytes and false for
// all other ETF-family formats. This is the load-bearing mutual-exclusion test.
//
// ETF tag constants used in discriminators (erts/emulator/beam/external.h):
//   VERSION_MAGIC       = 131 (0x83)
//   SMALL_TUPLE_EXT     = 104 ('h')
//   SMALL_INTEGER_EXT   =  97 ('a')
//   INTEGER_EXT         =  98 ('b')
//   LIST_EXT            = 108 ('l')
//   NIL_EXT             = 106 ('j')
//   SMALL_ATOM_UTF8_EXT = 119 ('w')
//   MAP_EXT             = 116 ('t')

use erly_trace::cprof::probe;

// ---------------------------------------------------------------------------
// Own fixtures -- positive cases.
// ---------------------------------------------------------------------------

const CPROF_TYPICAL: &[u8] = include_bytes!("../fixtures/cprof/typical-analyse-1/cprof.etf");
const CPROF_SINGLE_MODULE: &[u8] = include_bytes!("../fixtures/cprof/single-module/cprof.etf");
const CPROF_EMPTY: &[u8] = include_bytes!("../fixtures/cprof/empty/cprof.etf");

#[test]
fn probe_true_for_typical_analyse() {
    // 2-tuple {AllCallCount::integer(), [...]}
    assert!(
        probe(CPROF_TYPICAL),
        "probe should return true for typical aggregate analyse output"
    );
}

#[test]
fn probe_true_for_single_module() {
    // 3-tuple {Mod::atom(), ModCallCount::integer(), [...]}
    assert!(
        probe(CPROF_SINGLE_MODULE),
        "probe should return true for single-module analyse output"
    );
}

#[test]
fn probe_true_for_empty_analyse() {
    // 2-tuple {0, []} -- empty cprof result
    assert!(
        probe(CPROF_EMPTY),
        "probe should return true for empty cprof analyse output"
    );
}

// ---------------------------------------------------------------------------
// ETF-family siblings -- negative cases (mutual exclusion, load-bearing).
// ---------------------------------------------------------------------------

const MSACC_DATA: &[u8] = include_bytes!("../fixtures/msacc/typical-data/msacc.etf");
const MSACC_STATS: &[u8] = include_bytes!("../fixtures/msacc/typical-stats/msacc.etf");
const BOOT_START: &[u8] = include_bytes!("../../../erly-release/tests/fixtures/start.boot");
const BOOT_NO_DOT_ERLANG: &[u8] =
    include_bytes!("../../../erly-release/tests/fixtures/no_dot_erlang.boot");

#[test]
fn probe_false_for_msacc_data() {
    // msacc top-level is LIST_EXT (108), not SMALL_TUPLE_EXT (104).
    assert!(
        !probe(MSACC_DATA),
        "probe must return false for msacc_data bytes (ETF family mutual exclusion)"
    );
}

#[test]
fn probe_false_for_msacc_stats() {
    assert!(
        !probe(MSACC_STATS),
        "probe must return false for msacc_stats bytes (ETF family mutual exclusion)"
    );
}

#[test]
fn probe_false_for_boot_script_start() {
    // boot-script 3-tuple second element is SMALL_TUPLE_EXT (104 = {Name, Vsn}),
    // not an integer; probe distinguishes this from cprof 3-tuple.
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
    // Valid tuple structure but wrong ETF version prefix.
    assert!(!probe(&[0x84, 104, 2, 97, 0]));
}

#[test]
fn probe_false_for_list_ext() {
    // An ETF list (not a tuple) -- should not match cprof.
    // bytes: 0x83, LIST_EXT(108), length 4 bytes, ...
    let bytes = [0x83u8, 108, 0, 0, 0, 1, 97, 42, 106];
    assert!(!probe(&bytes));
}

#[test]
fn probe_false_for_nil_ext() {
    // Empty list -- ETF NIL_EXT (106).
    let bytes = [0x83u8, 106];
    assert!(!probe(&bytes));
}

#[test]
fn probe_false_for_op_framed_binary() {
    // Op-framed format (fprof / trace-events): first byte 0x00, not 0x83.
    let bytes = [0x00u8, 0x00, 0x00, 0x00, 0x07, 0x83, 104, 4, 0];
    assert!(!probe(&bytes));
}

#[test]
fn probe_false_for_arity_1_tuple() {
    // 1-tuple {integer} -- arity 1 is not a valid cprof shape.
    let bytes = [0x83u8, 104, 1, 97, 42];
    assert!(!probe(&bytes));
}

#[test]
fn probe_false_for_arity_4_tuple() {
    // 4-tuple -- not a valid cprof shape.
    let bytes = [0x83u8, 104, 4, 97, 42, 97, 0, 97, 0, 97, 0];
    assert!(!probe(&bytes));
}

#[test]
fn probe_false_for_3tuple_integer_first() {
    // 3-tuple where first element is an integer (not atom), e.g. {42, 0, []}.
    // This does not match cprof 3-tuple (which requires atom first).
    let bytes = [0x83u8, 104, 3, 97, 42, 97, 0, 106];
    assert!(!probe(&bytes));
}
