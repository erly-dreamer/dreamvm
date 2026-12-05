// probe() tests for `erly_etf::consult::probe`.
//
// Positive cases are Erlang term-source bytes (`file:consult/1`-compatible
// text); negative cases are a representative set of binary formats drawn
// from the workspace fixtures below. The probe is a deliberately weak text
// heuristic, not a binary-format detector (other text formats can share
// its term starters), so consumers run it last and confirm with the
// parser.
//
// Term-starter bytes (legal first non-whitespace):
//   '{' '[' '"' '\'' '0'-'9' '$' '<' 'a'-'z' '-'

use erly_etf::consult::probe;

// ---------------------------------------------------------------------------
// Fixtures from other crates for negative cases.
// ---------------------------------------------------------------------------

// BEAM IFF container: b"FOR1..."
const BEAM_BYTES: &[u8] = include_bytes!("../../../erly-symbols/tests/fixtures/test_simple.beam");

// ETF family siblings
const CPROF_BYTES: &[u8] =
    include_bytes!("../../../erly-trace/tests/fixtures/cprof/typical-analyse-1/cprof.etf");
const MSACC_BYTES: &[u8] =
    include_bytes!("../../../erly-trace/tests/fixtures/msacc/typical-data/msacc.etf");
const BOOT_BYTES: &[u8] = include_bytes!("../../../erly-release/tests/fixtures/start.boot");

// DETS fixture: cookie at bytes[4..8]
const DETS_BYTES: &[u8] =
    include_bytes!("../../../erly-storage/tests/fixtures/dets/set-typical.dets");

// disk_log fixture: LOGMAGIC at bytes[0..4]
const DISK_LOG_BYTES: &[u8] =
    include_bytes!("../../../erly-storage/tests/fixtures/disk_log/halt-typical.log");

// ETS snapshot: same disk_log magic
const ETS_BYTES: &[u8] =
    include_bytes!("../../../erly-storage/tests/fixtures/ets/set-typical/snapshot.ets");

// Gleam cache: Cap'n Proto packed
const GLEAM_BYTES: &[u8] =
    include_bytes!("../../../erly-syntax/tests/fixtures/gleam_external.cache");

// ---------------------------------------------------------------------------
// Positive cases -- real Erlang term-source text.
// ---------------------------------------------------------------------------

#[test]
fn probe_true_for_tuple_term() {
    assert!(probe(b"{hello, world}."));
}

#[test]
fn probe_true_for_list_term() {
    assert!(probe(b"[a, b, c]."));
}

#[test]
fn probe_true_for_atom_term() {
    assert!(probe(b"true."));
}

#[test]
fn probe_true_for_integer_term() {
    assert!(probe(b"42."));
}

#[test]
fn probe_true_for_negative_integer() {
    assert!(probe(b"-1."));
}

#[test]
fn probe_true_for_float_term() {
    assert!(probe(b"3.14."));
}

#[test]
fn probe_true_for_string_literal() {
    assert!(probe(b"\"hello\"."));
}

#[test]
fn probe_true_for_quoted_atom() {
    assert!(probe(b"'hello world'."));
}

#[test]
fn probe_true_for_char_literal() {
    assert!(probe(b"$A."));
}

#[test]
fn probe_true_for_binary_literal() {
    assert!(probe(b"<<1, 2, 3>>."));
}

#[test]
fn probe_true_after_leading_whitespace() {
    assert!(probe(b"  \n\t{key, value}.\n"));
}

#[test]
fn probe_true_after_comment() {
    assert!(probe(b"% This is a comment\n{hello}.\n"));
}

#[test]
fn probe_true_for_appup_like_content() {
    // Typical .appup file starts with `{"1.0.0", ...}`.
    assert!(probe(
        b"{\"1.0.0\", [{load_module, foo}], [{load_module, foo}]}.\n"
    ));
}

// ---------------------------------------------------------------------------
// Negative cases -- binary formats.
// ---------------------------------------------------------------------------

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

#[test]
fn probe_false_for_raw_etf_blob() {
    // 0x83 version byte is outside ASCII text range.
    assert!(!probe(CPROF_BYTES));
}

// ---------------------------------------------------------------------------
// Edge cases.
// ---------------------------------------------------------------------------

#[test]
fn probe_false_for_empty_bytes() {
    assert!(!probe(b""));
}

#[test]
fn probe_false_for_all_whitespace() {
    assert!(!probe(b"   \n\t  "));
}

#[test]
fn probe_false_for_all_zeros() {
    assert!(!probe(&[0u8; 32]));
}

#[test]
fn probe_false_for_non_utf8() {
    // 0xFF is not valid UTF-8.
    assert!(!probe(&[0xFF, 0x00, 0x00]));
}

#[test]
fn probe_false_for_comment_only() {
    // A file with only comments and no terms should probe false.
    assert!(!probe(b"% just a comment\n"));
}

#[test]
fn probe_false_for_uppercase_only() {
    // Uppercase letters (variables in Erlang) are not term starters in
    // file:consult/1.
    assert!(!probe(b"Variable."));
}

#[test]
fn probe_true_for_map_literal() {
    // Map literals (#{...}) start with '#' and are accepted by file:consult/1
    // (OTP R17+; erl_parse:normalise/1 handles map_expr).
    assert!(probe(b"#{a => 1}."));
}

#[test]
fn probe_true_for_map_after_whitespace() {
    assert!(probe(b"  \n#{key => value}.\n"));
}
