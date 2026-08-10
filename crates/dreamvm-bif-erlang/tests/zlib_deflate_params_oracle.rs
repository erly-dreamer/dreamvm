//! Differential oracle: `zlib:deflateParams/3` mid-stream continuity.
//!
//! OTP's `zlib:deflateParams/3` changes the compression level/strategy on a LIVE
//! `z_stream` (its NIF calls the C `deflateParams`), so a
//! `deflate(sync)` -> `deflateParams` -> `deflate(finish)` sequence produces ONE
//! stream that inflates back to the original input. DREAM previously RESET the
//! encoder on `deflateParams`, emitting two INDEPENDENT zlib streams whose
//! concatenation does NOT inflate as one -- a real divergence from C BEAM.
//!
//! This test drives that exact sequence through DREAM's zlib BIFs and asserts:
//!   1. DREAM's concatenated output is BYTE-IDENTICAL to OTP 29.0.5's (the
//!      committed `<case>.full` oracle bytes -- same C zlib, so byte-exact).
//!   2. DREAM's output inflates back to the original input as ONE stream.
//!   3. OTP's own `<case>.full` bytes inflate via DREAM back to the input
//!      (DREAM decodes a real OTP `deflateParams` stream).
//!
//! Pre-fix (the reset bug) assertions (1) and (2) FAIL: the post-params chunk is
//! a fresh zlib stream (`78 9c ...`) spliced mid-output, so `uncompress` of the
//! concatenation truncates / errors and the bytes differ from OTP.
//!
//! Oracle: `tests/oracles/zlib_deflate_params.txt`, generated against the
//! `mise.toml`-pinned OTP 29.0.5 (`zlib:deflateInit/6` -> `deflate(sync)` ->
//! `deflateParams/3` -> `deflate(finish)`). See ADR 0008 (differential oracle).

use dreamvm_bif_erlang::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprView, Term};

// The two plaintext halves fed across the param change. These MUST match the
// `Data1`/`Data2` the oracle was generated from; `<case>.input` cross-checks it.
const DATA1: &[u8] =
    b"The quick brown fox jumps over the lazy dog. Pack my box with five dozen liquor jugs. ";
const DATA2: &[u8] = b"How vexingly quick daft zebras jump! Sphinx of black quartz, judge my vow. \
The five boxing wizards jump quickly. ";

/// A compression level argument: either an atom (`default`, `best_speed`, ...)
/// or an integer 0..9.
enum Level {
    Atom(&'static str),
    Int(i64),
}

impl Level {
    fn term(&self) -> Term {
        match self {
            Level::Atom(a) => atom_term(a),
            Level::Int(n) => Term::int(*n),
        }
    }
}

/// (oracle key prefix, L1, L2, S1, S2). Mirrors the cases in the oracle escript.
struct Case {
    name: &'static str,
    l1: Level,
    l2: Level,
    s1: &'static str,
    s2: &'static str,
}

fn cases() -> Vec<Case> {
    vec![
        Case {
            name: "z_default_to_best",
            l1: Level::Atom("default"),
            l2: Level::Atom("best_compression"),
            s1: "default",
            s2: "default",
        },
        Case {
            name: "z_speed_to_best",
            l1: Level::Atom("best_speed"),
            l2: Level::Atom("best_compression"),
            s1: "default",
            s2: "default",
        },
        Case {
            name: "z_strat_default_to_huffman",
            l1: Level::Atom("default"),
            l2: Level::Atom("default"),
            s1: "default",
            s2: "huffman_only",
        },
        Case {
            name: "z_strat_6_to_rle",
            l1: Level::Int(6),
            l2: Level::Int(6),
            s1: "default",
            s2: "rle",
        },
    ]
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom_term(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid atom"))
}

fn ok_term(r: NativeOutcome) -> Term {
    match r {
        NativeOutcome::Return(t) => t,
        NativeOutcome::Except(e) => panic!(
            "expected Ok, got exception class={} reason={:?}",
            e.class.as_str(),
            e.value
        ),
        _ => unreachable!("zlib BIFs are synchronous"),
    }
}

fn as_binary(t: &Term) -> Vec<u8> {
    // The streaming `zlib` calls answer an `iolist()` (`zlib:deflate/2,3`,
    // `inflate/2,3`, `safeInflate/2`), the one-shots a binary. Accept either
    // and flatten, which is what `iolist_to_binary/1` does in every OTP
    // example of these functions.
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.view() {
            ReprView::Binary(b) => {
                out.extend_from_slice(b);
                return out;
            }
            ReprView::Nil => return out,
            ReprView::Cons(head, tail) => {
                out.extend_from_slice(&as_binary(head));
                cur = tail.clone();
            }
            other => panic!("expected binary or iolist, got {other:?}"),
        }
    }
}

fn from_hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

/// Parse the `key hex` oracle (one entry per non-comment line).
fn load_oracle() -> Vec<(String, Vec<u8>)> {
    let raw = include_str!("oracles/zlib_deflate_params.txt");
    raw.lines()
        .filter(|l| !l.trim_start().starts_with('#') && !l.trim().is_empty())
        .map(|l| {
            let mut it = l.split_whitespace();
            let key = it.next().expect("oracle key").to_string();
            let hex = it.next().unwrap_or("");
            (key, from_hex(hex))
        })
        .collect()
}

fn oracle_get(oracle: &[(String, Vec<u8>)], key: &str) -> Vec<u8> {
    oracle
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.clone())
        .unwrap_or_else(|| panic!("oracle missing key {key}"))
}

// ---------------------------------------------------------------------------
// The differential test
// ---------------------------------------------------------------------------

#[test]
fn deflate_params_continuity_byte_exact_with_otp() {
    let bif = BifTable::new();
    let open = bif.lookup("zlib", "open", 0).expect("open/0");
    let close = bif.lookup("zlib", "close", 1).expect("close/1");
    let init6 = bif.lookup("zlib", "deflateInit", 6).expect("deflateInit/6");
    let deflate = bif.lookup("zlib", "deflate", 3).expect("deflate/3");
    let params = bif
        .lookup("zlib", "deflateParams", 3)
        .expect("deflateParams/3");
    let deflate_end = bif.lookup("zlib", "deflateEnd", 1).expect("deflateEnd/1");
    let uncompress = bif.lookup("zlib", "uncompress", 1).expect("uncompress/1");

    let oracle = load_oracle();
    let mut original = DATA1.to_vec();
    original.extend_from_slice(DATA2);

    for case in cases() {
        // Provenance: the test's plaintext must match what the oracle encoded.
        let oracle_input = oracle_get(&oracle, &format!("{}.input", case.name));
        assert_eq!(
            oracle_input, original,
            "case {}: test DATA1++DATA2 disagrees with oracle .input",
            case.name
        );
        let otp_full = oracle_get(&oracle, &format!("{}.full", case.name));

        // Drive the live sequence: init(L1,S1) -> deflate(sync) ->
        // deflateParams(L2,S2) -> deflate(finish).
        let z = ok_term(bif.dispatch(open, &[]));
        ok_term(bif.dispatch(
            init6,
            &[
                z.clone(),
                case.l1.term(),
                atom_term("deflated"),
                Term::int(15),
                Term::int(8),
                atom_term(case.s1),
            ],
        ));
        let out1 = as_binary(&ok_term(bif.dispatch(
            deflate,
            &[z.clone(), Term::binary(DATA1.to_vec()), atom_term("sync")],
        )));

        let params_ret =
            ok_term(bif.dispatch(params, &[z.clone(), case.l2.term(), atom_term(case.s2)]));
        assert!(
            matches!(params_ret.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "case {}: deflateParams must return ok",
            case.name
        );

        let out2 = as_binary(&ok_term(bif.dispatch(
            deflate,
            &[z.clone(), Term::binary(DATA2.to_vec()), atom_term("finish")],
        )));
        ok_term(bif.dispatch(deflate_end, std::slice::from_ref(&z)));
        ok_term(bif.dispatch(close, std::slice::from_ref(&z)));

        let mut dream_full = out1.clone();
        dream_full.extend_from_slice(&out2);

        // (1) BYTE-IDENTICAL to OTP's live deflateParams stream.
        assert_eq!(
            dream_full,
            otp_full,
            "case {}: DREAM deflateParams output diverges from OTP byte-for-byte.\n  \
             DREAM ({} bytes): {}\n  OTP   ({} bytes): {}",
            case.name,
            dream_full.len(),
            dream_full
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
            otp_full.len(),
            otp_full
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
        );

        // (2) DREAM's output inflates back to the original as ONE stream.
        let dream_inflated = as_binary(&ok_term(
            bif.dispatch(uncompress, &[Term::binary(dream_full.clone())]),
        ));
        assert_eq!(
            dream_inflated, original,
            "case {}: DREAM output must inflate as one stream to the original",
            case.name
        );

        // (3) OTP's real deflateParams stream inflates via DREAM to the original.
        let otp_inflated = as_binary(&ok_term(
            bif.dispatch(uncompress, &[Term::binary(otp_full.clone())]),
        ));
        assert_eq!(
            otp_inflated, original,
            "case {}: DREAM must inflate OTP's deflateParams stream to the original",
            case.name
        );
    }
}
