// probe() tests for erly_storage::dets.
//
// `dets::probe` checks bytes[4..8] for the DETS cookie (?MAGIC =
// 0x00ab_cdef, from dets.hrl:33). That single fixed-position cookie is
// a shallow discriminator: within the fixture corpus checked below no
// other committed format collides with it. That corpus is what these
// negatives witness -- not a categorical proof over all byte streams.
//
// DETS header layout (dets_v9.erl:474-476):
//   bytes[0..4]  -- FreeList pointer (varies per file)
//   bytes[4..8]  -- Cookie = 0x00ab_cdef

use erly_storage::dets::probe;

// ---------------------------------------------------------------------------
// Own fixtures -- positive cases.
// ---------------------------------------------------------------------------

const DETS_SET: &[u8] = include_bytes!("../fixtures/dets/set-typical.dets");
const DETS_BAG: &[u8] = include_bytes!("../fixtures/dets/bag-typical.dets");
const DETS_DUPBAG: &[u8] = include_bytes!("../fixtures/dets/duplicate-bag-typical.dets");

#[test]
fn probe_true_for_set_typical() {
    assert!(
        probe(DETS_SET),
        "probe should return true for set-typical.dets"
    );
}

#[test]
fn probe_true_for_bag_typical() {
    assert!(
        probe(DETS_BAG),
        "probe should return true for bag-typical.dets"
    );
}

#[test]
fn probe_true_for_duplicate_bag_typical() {
    assert!(
        probe(DETS_DUPBAG),
        "probe should return true for duplicate-bag-typical.dets"
    );
}

// ---------------------------------------------------------------------------
// Negative cases -- other binary formats.
// ---------------------------------------------------------------------------

// BEAM IFF container: b"FOR1..."
const BEAM_BYTES: &[u8] = include_bytes!("../../../erly-symbols/tests/fixtures/test_simple.beam");

// ETF family: SMALL_TUPLE_EXT outer
const CPROF_BYTES: &[u8] =
    include_bytes!("../../../erly-trace/tests/fixtures/cprof/typical-analyse-1/cprof.etf");

// ETF family: LIST_EXT outer
const MSACC_BYTES: &[u8] =
    include_bytes!("../../../erly-trace/tests/fixtures/msacc/typical-data/msacc.etf");

// ETF family: boot-script
const BOOT_BYTES: &[u8] = include_bytes!("../../../erly-release/tests/fixtures/start.boot");

// disk_log: LOGMAGIC at bytes[0..4]
const DISK_LOG_BYTES: &[u8] = include_bytes!("../fixtures/disk_log/halt-typical.log");

// ETS snapshot: same disk_log magic
const ETS_BYTES: &[u8] = include_bytes!("../fixtures/ets/set-typical/snapshot.ets");

// Gleam cache: Cap'n Proto packed
const GLEAM_BYTES: &[u8] =
    include_bytes!("../../../erly-syntax/tests/fixtures/gleam_external.cache");

#[test]
fn probe_false_for_beam_iff() {
    assert!(!probe(BEAM_BYTES));
}

#[test]
fn probe_false_for_cprof_etf() {
    // ETF bytes[4..8] are not the DETS magic.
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
fn probe_false_for_disk_log() {
    assert!(!probe(DISK_LOG_BYTES));
}

#[test]
fn probe_false_for_ets_snapshot() {
    assert!(!probe(ETS_BYTES));
}

#[test]
fn probe_false_for_gleam_cache() {
    assert!(!probe(GLEAM_BYTES));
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
fn probe_false_for_7_bytes() {
    // 7 bytes -- too short to read the cookie at offset 4.
    assert!(!probe(&[0u8, 0, 0, 0, 0x00, 0xab, 0xcd]));
}

#[test]
fn probe_false_for_magic_at_wrong_offset() {
    // Magic at bytes[0..4], not bytes[4..8] -- should not match.
    let mut buf = [0u8; 12];
    buf[0] = 0x00;
    buf[1] = 0xab;
    buf[2] = 0xcd;
    buf[3] = 0xef;
    assert!(!probe(&buf));
}

#[test]
fn probe_false_for_text_bytes() {
    assert!(!probe(b"=erl_crash_dump:"));
}

#[test]
fn probe_true_for_exact_8_bytes_with_magic() {
    // Minimum probe: 8 bytes with the magic at the correct offset.
    let buf: [u8; 8] = [0x00, 0x00, 0x18, 0x53, 0x00, 0xab, 0xcd, 0xef];
    assert!(probe(&buf));
}
