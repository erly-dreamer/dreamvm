// probe() tests for erly_release::boot_script.
//
// ADR 0018: boot_script::probe is a prefix discriminator. It must return
// true for the committed .boot fixtures and false for the other
// ETF-family fixtures and hand-built prefixes checked here. It is not an
// exhaustive exclusion: any `{script, _, _}` prefix probes true (see the
// probe rustdoc for the known overlap).
//
// ETF tag constants used in discriminators (erts/emulator/beam/external.h):
//   VERSION_MAGIC       = 131 (0x83)
//   SMALL_TUPLE_EXT     = 104 ('h')
//   SMALL_ATOM_UTF8_EXT = 119 ('w')
//   ATOM_UTF8_EXT       = 118 ('v')
//   ATOM_EXT            = 100 ('d')
//   SMALL_ATOM_EXT      = 115 ('s')
//   LIST_EXT            = 108 ('l')
//   NIL_EXT             = 106 ('j')
//   INTEGER_EXT         =  98 ('b')

use erly_release::boot_script::probe;

// ---------------------------------------------------------------------------
// Own fixtures -- positive cases.
// ---------------------------------------------------------------------------

const BOOT_START: &[u8] = include_bytes!("../fixtures/start.boot");
const BOOT_NO_DOT_ERLANG: &[u8] = include_bytes!("../fixtures/no_dot_erlang.boot");

#[test]
fn probe_true_for_start_boot() {
    // {script, {"Erlang/OTP ...", "..."}, [...]} -- canonical bootstrap.
    assert!(probe(BOOT_START), "probe should return true for start.boot");
}

#[test]
fn probe_true_for_no_dot_erlang_boot() {
    assert!(
        probe(BOOT_NO_DOT_ERLANG),
        "probe should return true for no_dot_erlang.boot"
    );
}

// ---------------------------------------------------------------------------
// Constructed positive cases -- different atom encodings for the 'script' tag.
// ---------------------------------------------------------------------------

/// Build a minimal boot-script prefix with the given atom tag encoding the
/// name `script`.
fn boot_prefix_with_tag(atom_tag: u8, two_byte_len: bool) -> Vec<u8> {
    let mut v = vec![0x83u8, 104, 3, atom_tag];
    if two_byte_len {
        v.extend_from_slice(&[0x00, 0x06]); // 2-byte BE length = 6
    } else {
        v.push(0x06); // 1-byte length = 6
    }
    v.extend_from_slice(b"script");
    // Append a dummy second element (SMALL_TUPLE_EXT arity 2 = {Name, Vsn})
    // and a dummy third element (NIL_EXT = empty list) to form a valid skeleton.
    v.extend_from_slice(&[104, 2, 106, 106, 106]);
    v
}

#[test]
fn probe_true_for_atom_ext_encoding() {
    // ATOM_EXT (100) with 2-byte length prefix.
    let bytes = boot_prefix_with_tag(100, true);
    assert!(
        probe(&bytes),
        "probe should return true for ATOM_EXT-encoded 'script' tag"
    );
}

#[test]
fn probe_true_for_atom_utf8_ext_encoding() {
    // ATOM_UTF8_EXT (118) with 2-byte length prefix.
    let bytes = boot_prefix_with_tag(118, true);
    assert!(
        probe(&bytes),
        "probe should return true for ATOM_UTF8_EXT-encoded 'script' tag"
    );
}

#[test]
fn probe_true_for_small_atom_ext_encoding() {
    // SMALL_ATOM_EXT (115) with 1-byte length prefix.
    let bytes = boot_prefix_with_tag(115, false);
    assert!(
        probe(&bytes),
        "probe should return true for SMALL_ATOM_EXT-encoded 'script' tag"
    );
}

#[test]
fn probe_true_for_small_atom_utf8_ext_encoding() {
    // SMALL_ATOM_UTF8_EXT (119) with 1-byte length prefix. This is the
    // encoding OTP currently emits for atoms.
    let bytes = boot_prefix_with_tag(119, false);
    assert!(
        probe(&bytes),
        "probe should return true for SMALL_ATOM_UTF8_EXT-encoded 'script' tag"
    );
}

// ---------------------------------------------------------------------------
// ETF-family siblings -- negative cases (mutual exclusion, load-bearing).
// ---------------------------------------------------------------------------

const CPROF_TYPICAL: &[u8] =
    include_bytes!("../../../erly-trace/tests/fixtures/cprof/typical-analyse-1/cprof.etf");
const CPROF_SINGLE_MODULE: &[u8] =
    include_bytes!("../../../erly-trace/tests/fixtures/cprof/single-module/cprof.etf");
const CPROF_EMPTY: &[u8] =
    include_bytes!("../../../erly-trace/tests/fixtures/cprof/empty/cprof.etf");
const MSACC_DATA: &[u8] =
    include_bytes!("../../../erly-trace/tests/fixtures/msacc/typical-data/msacc.etf");
const MSACC_STATS: &[u8] =
    include_bytes!("../../../erly-trace/tests/fixtures/msacc/typical-stats/msacc.etf");

#[test]
fn probe_false_for_cprof_typical() {
    // cprof typical: 2-tuple (arity 2 != 3).
    assert!(
        !probe(CPROF_TYPICAL),
        "probe must return false for cprof typical bytes (arity 2, not 3)"
    );
}

#[test]
fn probe_false_for_cprof_single_module() {
    // cprof single-module: 3-tuple but first atom is the module name
    // (12 bytes, e.g. 'cprof_worker'), not the 6-byte 'script'.
    assert!(
        !probe(CPROF_SINGLE_MODULE),
        "probe must return false for cprof single-module bytes (atom != 'script')"
    );
}

#[test]
fn probe_false_for_cprof_empty() {
    // cprof empty: 2-tuple (arity 2 != 3).
    assert!(
        !probe(CPROF_EMPTY),
        "probe must return false for cprof empty bytes (ETF family mutual exclusion)"
    );
}

#[test]
fn probe_false_for_msacc_data() {
    // msacc top-level is LIST_EXT (108), not SMALL_TUPLE_EXT.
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
    // Valid structure but wrong ETF version prefix.
    assert!(!probe(&[
        0x84, 104, 3, 119, 6, b's', b'c', b'r', b'i', b'p', b't'
    ]));
}

#[test]
fn probe_false_for_3tuple_wrong_atom_name() {
    // 3-tuple with atom tag but name is "sript" (not "script", 5 bytes):
    // rejected by the length check.
    let bytes = [0x83u8, 104, 3, 119, 5, b's', b'r', b'i', b'p', b't'];
    assert!(!probe(&bytes));
}

#[test]
fn probe_false_for_3tuple_same_length_wrong_atom_name() {
    // "scrapt" has the same 6-byte length as "script", so only the name
    // comparison rejects it.
    let bytes = [0x83u8, 104, 3, 119, 6, b's', b'c', b'r', b'a', b'p', b't'];
    assert!(!probe(&bytes));
}

#[test]
fn probe_false_for_3tuple_non_atom_first() {
    // 3-tuple where first element is an integer, not an atom.
    let bytes = [0x83u8, 104, 3, 97, 42, 106, 106];
    assert!(!probe(&bytes));
}

#[test]
fn probe_false_for_2tuple() {
    // 2-tuple -- boot-script is always arity 3.
    let bytes = [
        0x83u8, 104, 2, 119, 6, b's', b'c', b'r', b'i', b'p', b't', 106,
    ];
    assert!(!probe(&bytes));
}

#[test]
fn probe_false_for_op_framed_binary() {
    // Op-framed format (fprof / trace-events): first byte 0x00, not 0x83.
    let bytes = [0x00u8, 0x00, 0x00, 0x00, 0x07, 0x83, 104, 3, 0];
    assert!(!probe(&bytes));
}
