//! Edge-gap differential battery for the `zlib` / checksum surface vs OTP 29.0.1.
//!
//! Complements `zlib_oracle.rs` (the byte-exact one-shot oracle) and the unit
//! tests in `zlib_mod.rs`. This file targets the remaining differential edge
//! cases the broad sweep surfaced -- the ones small fixtures and happy-path
//! round-trips never exercised:
//!
//! 1. **Raw-deflate `deflateSetDictionary` Adler-32 SEED.** OTP returns
//!    `adler32(0, Dict)` (seed 0) for raw streams but `adler32(1, Dict)`
//!    (seed 1, == `erlang:adler32/1`) for zlib streams. DREAM previously
//!    returned seed 1 for both, diverging on raw streams by the seed offset.
//!    `erts/emulator/nifs/common/zlib_nif.c:655-664`.
//!
//! 2. **Cross-VM >64KB round-trips.** OTP-produced `compress`/`gzip`/`zip`
//!    streams whose plaintext AND compressed form both exceed 64KB must
//!    `uncompress`/`gunzip`/`unzip` on DREAM to byte-identical plaintext. This
//!    is the regression guard for the prior 4096-byte truncation class, driven
//!    through the one-shot decompressors with an incompressible input so the
//!    compressed form stays large too.
//!
//! 3. **crc32/adler32 continuation form exact values.** `erlang:crc32/2` and
//!    `erlang:adler32/2` continued from a split checksum must equal the
//!    one-shot over the whole input -- and both must match OTP's exact integers
//!    (checksums are deterministic, so byte-equality is the hard anchor).
//!
//! 4. **`zlib:close/1` double-close.** A second `close/1` on an already-closed
//!    stream raises `error:not_initialized` (the resource is gone), not `ok`.
//!
//! 5. **`inflateEnd` on incomplete streams raises `data_error`.** OTP's NIF
//!    raises `Z_DATA_ERROR` when `inflateEnd` is called on a stream that has not
//!    seen `Z_STREAM_END` (i.e., the stream was never used or was only partially
//!    inflated). DREAM previously returned `ok` for these cases.
//!    `erts/emulator/nifs/common/zlib_nif.c:919-923`.
//!
//! 6. **`deflateEnd` with buffered (unfinished) input raises `data_error`.** OTP
//!    raises `Z_DATA_ERROR` from `deflateEnd` when there is still buffered input
//!    that was not flushed with `finish`. DREAM previously returned `ok`.
//!    `erts/emulator/nifs/common/zlib_nif.c:706-708`.
//!
//! All golden values were produced under `mise x erlang@29.0.1 -- escript`.
//! See `tests/oracles/zlib_edge_gaps.txt` for the committed OTP byte streams.

use dreamvm_bif_erlang::BifTable;
use dreamvm_error::BifReturn;
use dreamvm_term::{ReprView, Term};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn from_hex(s: &str) -> Vec<u8> {
    assert!(s.len().is_multiple_of(2), "hex must be even length");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex"))
        .collect()
}

fn atom_term(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("valid atom"))
}

fn ok_term(r: Result<BifReturn, dreamvm_error::Exception>) -> Term {
    match r {
        Ok(BifReturn::Term(t)) => t,
        Ok(other) => panic!("expected a plain Term return, got {other:?}"),
        Err(e) => panic!(
            "expected Ok but got exception class={} reason={:?}",
            e.class.as_str(),
            e.value
        ),
    }
}

fn as_int(t: &Term) -> i64 {
    match t.view() {
        ReprView::Int(n) => n,
        other => panic!("expected Int, got {other:?}"),
    }
}

fn as_binary(t: &Term) -> Vec<u8> {
    match t.view() {
        ReprView::Binary(b) => b.to_vec(),
        other => panic!("expected Binary, got {other:?}"),
    }
}

/// Parse the `<key> <hex>` oracle file into key -> raw bytes.
fn oracle() -> std::collections::HashMap<String, Vec<u8>> {
    let raw = include_str!("oracles/zlib_edge_gaps.txt");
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

// ---------------------------------------------------------------------------
// 1. Raw-deflate deflateSetDictionary uses Adler-32 seed 0 (the fixed bug)
// ---------------------------------------------------------------------------

/// A raw-deflate stream's `deflateSetDictionary/2` returns `adler32(0, Dict)`
/// (seed 0), while a zlib stream's returns `adler32(1, Dict)` (seed 1). These
/// differ for every non-empty dictionary by the Adler-32 seed offset.
///
/// OTP 29.0.1 golden (Dict = "the quick brown fox dictionary preset words"):
///   raw stream  -> 1715277963  (adler32(0, Dict))
///   zlib stream -> 1718096012  (adler32(1, Dict) == erlang:adler32(Dict))
///
/// Pre-fix DREAM returned 1718096012 (seed 1) for the raw stream too, an exact
/// checksum divergence on a deterministic anchor. `erlang:adler32(Dict)` below
/// confirms the seed-1 value, so the raw assertion is a true seed differential,
/// not a transcription typo.
#[test]
fn deflate_set_dictionary_raw_uses_adler_seed_zero() {
    let bif = BifTable::new();
    let dict = b"the quick brown fox dictionary preset words".to_vec();

    // erlang:adler32(Dict) -- the seed-1 reference the zlib stream must return.
    let adler1_ref = bif
        .lookup("erlang", "adler32", 1)
        .expect("erlang:adler32/1");
    let adler_seed1 = as_int(&ok_term(
        bif.dispatch(adler1_ref, &[Term::binary(dict.clone())]),
    )) as u32;
    assert_eq!(adler_seed1, 1718096012, "erlang:adler32(Dict) anchor");

    let open_ref = bif.lookup("zlib", "open", 0).expect("zlib:open/0");
    let close_ref = bif.lookup("zlib", "close", 1).expect("zlib:close/1");
    let init6_ref = bif
        .lookup("zlib", "deflateInit", 6)
        .expect("zlib:deflateInit/6");
    let init1_ref = bif
        .lookup("zlib", "deflateInit", 1)
        .expect("zlib:deflateInit/1");
    let setdict_ref = bif
        .lookup("zlib", "deflateSetDictionary", 2)
        .expect("zlib:deflateSetDictionary/2");

    // --- raw-deflate stream (WindowBits = -15): seed 0.
    let z = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(
        init6_ref,
        &[
            z.clone(),
            atom_term("default"),
            atom_term("deflated"),
            Term::int(-15),
            Term::int(8),
            atom_term("default"),
        ],
    ));
    let raw_adler = as_int(&ok_term(
        bif.dispatch(setdict_ref, &[z.clone(), Term::binary(dict.clone())]),
    )) as u32;
    ok_term(bif.dispatch(close_ref, &[z]));
    assert_eq!(
        raw_adler, 1715277963,
        "raw deflateSetDictionary must return adler32(0, Dict) (seed 0), got {raw_adler}"
    );
    assert_ne!(
        raw_adler, adler_seed1,
        "raw stream must NOT return the seed-1 checksum"
    );

    // --- zlib stream (deflateInit/1): seed 1 (unchanged, regression guard).
    let z = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(init1_ref, std::slice::from_ref(&z)));
    let zlib_adler = as_int(&ok_term(
        bif.dispatch(setdict_ref, &[z.clone(), Term::binary(dict.clone())]),
    )) as u32;
    ok_term(bif.dispatch(close_ref, &[z]));
    assert_eq!(
        zlib_adler, 1718096012,
        "zlib deflateSetDictionary must return adler32(1, Dict) (seed 1)"
    );
}

// ---------------------------------------------------------------------------
// 2. Cross-VM >64KB round-trips (the truncation-class regression guard)
// ---------------------------------------------------------------------------

/// DREAM must decompress OTP-produced `compress`/`gzip`/`zip` streams whose
/// plaintext is 70000 bytes (over 64KB) back to byte-identical plaintext. The
/// input is incompressible pseudo-random data, so the compressed forms are ALSO
/// over 64KB, stressing both the input-buffering and output-flushing paths past
/// the prior 4096-byte working-buffer truncation boundary.
#[test]
fn cross_vm_large_oneshot_roundtrips_no_truncation() {
    let oracle = oracle();
    let orig = oracle.get("big_orig").expect("big_orig");
    assert!(orig.len() > 65536, "fixture must exceed 64KB to be a guard");

    let bif = BifTable::new();

    for (compressed_key, decomp_fn) in [
        ("big_compress", "uncompress"),
        ("big_gzip", "gunzip"),
        ("big_zip", "unzip"),
    ] {
        let otp_compressed = oracle
            .get(compressed_key)
            .unwrap_or_else(|| panic!("oracle missing {compressed_key}"));
        assert!(
            otp_compressed.len() > 65536,
            "{compressed_key}: incompressible input must keep compressed form >64KB"
        );

        let decomp_ref = bif
            .lookup("zlib", decomp_fn, 1)
            .unwrap_or_else(|| panic!("zlib:{decomp_fn}/1"));
        let out = as_binary(&ok_term(
            bif.dispatch(decomp_ref, &[Term::binary(otp_compressed.clone())]),
        ));
        assert_eq!(
            out.len(),
            orig.len(),
            "zlib:{decomp_fn} of OTP {compressed_key}: length {} != {} (truncation?)",
            out.len(),
            orig.len()
        );
        assert_eq!(
            &out, orig,
            "zlib:{decomp_fn} of OTP {compressed_key}: bytes diverge from plaintext"
        );
    }
}

// ---------------------------------------------------------------------------
// 3. crc32 / adler32 continuation forms -- exact OTP integers
// ---------------------------------------------------------------------------

/// `erlang:crc32/2` and `erlang:adler32/2` continued from a split checksum must
/// equal the one-shot over the whole input -- and both must match OTP's exact
/// deterministic integers. The split is 40000/30000 over the same >64KB input,
/// so the continuation form is exercised across the buffer boundary.
///
/// OTP 29.0.1 golden over `big_orig`:
///   crc32   = 2563239793, adler32 = 1980237423 (one-shot == split-continuation)
#[test]
fn checksum_continuation_forms_match_otp_exactly() {
    let oracle = oracle();
    let orig = oracle.get("big_orig").expect("big_orig");
    let (a, b) = orig.split_at(40000);

    let bif = BifTable::new();

    // --- crc32: one-shot vs continued, both == 2563239793.
    let crc1_ref = bif.lookup("erlang", "crc32", 1).expect("erlang:crc32/1");
    let crc2_ref = bif.lookup("erlang", "crc32", 2).expect("erlang:crc32/2");

    let crc_oneshot = as_int(&ok_term(
        bif.dispatch(crc1_ref, &[Term::binary(orig.clone())]),
    ));
    assert_eq!(crc_oneshot, 2563239793, "crc32 one-shot != OTP golden");

    let crc_a = ok_term(bif.dispatch(crc1_ref, &[Term::binary(a.to_vec())]));
    let crc_cont = as_int(&ok_term(
        bif.dispatch(crc2_ref, &[crc_a, Term::binary(b.to_vec())]),
    ));
    assert_eq!(
        crc_cont, crc_oneshot,
        "crc32/2 continuation must equal the one-shot over the whole input"
    );

    // --- adler32: one-shot vs continued, both == 1980237423.
    let adler1_ref = bif
        .lookup("erlang", "adler32", 1)
        .expect("erlang:adler32/1");
    let adler2_ref = bif
        .lookup("erlang", "adler32", 2)
        .expect("erlang:adler32/2");

    let adler_oneshot = as_int(&ok_term(
        bif.dispatch(adler1_ref, &[Term::binary(orig.clone())]),
    ));
    assert_eq!(adler_oneshot, 1980237423, "adler32 one-shot != OTP golden");

    let adler_a = ok_term(bif.dispatch(adler1_ref, &[Term::binary(a.to_vec())]));
    let adler_cont = as_int(&ok_term(
        bif.dispatch(adler2_ref, &[adler_a, Term::binary(b.to_vec())]),
    ));
    assert_eq!(
        adler_cont, adler_oneshot,
        "adler32/2 continuation must equal the one-shot over the whole input"
    );
}

// ---------------------------------------------------------------------------
// 4. zlib:close/1 double-close raises not_initialized
// ---------------------------------------------------------------------------

/// A second `zlib:close/1` on an already-closed stream raises
/// `error:not_initialized`, not `ok`. OTP destroys the NIF resource on first
/// close, so the second call cannot resolve the handle.
///
/// OTP probe (OTP 29.0.1): `Z = zlib:open(), zlib:close(Z), zlib:close(Z)` ->
/// `error:not_initialized`.
#[test]
fn close_twice_raises_not_initialized() {
    let bif = BifTable::new();
    let open_ref = bif.lookup("zlib", "open", 0).expect("zlib:open/0");
    let close_ref = bif.lookup("zlib", "close", 1).expect("zlib:close/1");

    let z = ok_term(bif.dispatch(open_ref, &[]));
    // First close: ok.
    let first = ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z)));
    assert!(
        matches!(first.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
        "first close must return ok, got {first:?}"
    );

    // Second close: error:not_initialized.
    match bif.dispatch(close_ref, &[z]) {
        Err(exc) => {
            assert_eq!(exc.class.as_str(), "error", "double-close class");
            match exc.value.view() {
                ReprView::Atom(a) => {
                    assert_eq!(a.atom().as_str(), "not_initialized", "double-close reason")
                }
                other => panic!("expected not_initialized atom, got {other:?}"),
            }
        }
        Ok(br) => panic!("double-close must raise, got {br:?}"),
    }
}

// ---------------------------------------------------------------------------
// 5. inflateEnd on incomplete streams raises data_error
// ---------------------------------------------------------------------------

/// `zlib:inflateEnd/1` on a stream that has not seen `Z_STREAM_END` must raise
/// `error:data_error`. OTP NIF source:
///
/// ```c
/// if(res == Z_OK && (!d->eos_seen || enif_ioq_size(d->input_queue) > 0)) {
///     res = Z_DATA_ERROR;
/// }
/// ```
/// (`erts/emulator/nifs/common/zlib_nif.c:921-923`)
///
/// Two cases that OTP treats as incomplete:
/// - The stream was `inflateInit`'d but never had any data inflated through it.
/// - The stream was partially inflated (less than the full compressed input was
///   consumed and `Z_STREAM_END` was not reached).
///
/// A stream that WAS fully inflated (saw `Z_STREAM_END`) returns `ok`.
#[test]
fn inflate_end_on_never_used_stream_raises_data_error() {
    let bif = BifTable::new();
    let open_ref = bif.lookup("zlib", "open", 0).expect("zlib:open/0");
    let inflate_init_ref = bif
        .lookup("zlib", "inflateInit", 1)
        .expect("zlib:inflateInit/1");
    let inflate_end_ref = bif
        .lookup("zlib", "inflateEnd", 1)
        .expect("zlib:inflateEnd/1");
    let close_ref = bif.lookup("zlib", "close", 1).expect("zlib:close/1");

    // inflateInit followed immediately by inflateEnd: data_error.
    let z = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(inflate_init_ref, std::slice::from_ref(&z)));

    match bif.dispatch(inflate_end_ref, std::slice::from_ref(&z)) {
        Err(exc) => {
            assert_eq!(
                exc.class.as_str(),
                "error",
                "inflateEnd on never-used stream: wrong exception class"
            );
            match exc.value.view() {
                ReprView::Atom(a) => assert_eq!(
                    a.atom().as_str(),
                    "data_error",
                    "inflateEnd on never-used stream must raise data_error, got {:?}",
                    a.atom().as_str()
                ),
                other => panic!("inflateEnd on never-used stream: non-atom reason: {other:?}"),
            }
        }
        Ok(br) => {
            panic!("inflateEnd on never-used stream must raise data_error but returned {br:?}")
        }
    }

    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z)));
}

/// `zlib:inflateEnd/1` on a COMPLETE inflate stream (saw `Z_STREAM_END`) returns
/// `ok`. Regression guard: ensure the fix does not break the happy path.
#[test]
fn inflate_end_on_complete_stream_returns_ok() {
    let bif = BifTable::new();
    let open_ref = bif.lookup("zlib", "open", 0).expect("zlib:open/0");
    let inflate_init_ref = bif
        .lookup("zlib", "inflateInit", 1)
        .expect("zlib:inflateInit/1");
    let inflate_ref = bif.lookup("zlib", "inflate", 2).expect("zlib:inflate/2");
    let inflate_end_ref = bif
        .lookup("zlib", "inflateEnd", 1)
        .expect("zlib:inflateEnd/1");
    let close_ref = bif.lookup("zlib", "close", 1).expect("zlib:close/1");
    let compress_ref = bif.lookup("zlib", "compress", 1).expect("zlib:compress/1");

    let input = Term::binary(b"inflate end complete stream test".to_vec());
    let compressed = ok_term(bif.dispatch(compress_ref, std::slice::from_ref(&input)));

    let z = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(inflate_init_ref, std::slice::from_ref(&z)));
    ok_term(bif.dispatch(inflate_ref, &[z.clone(), compressed]));

    let end_result = bif.dispatch(inflate_end_ref, std::slice::from_ref(&z));
    match end_result {
        Ok(BifReturn::Term(t)) => assert!(
            matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "inflateEnd after complete inflate must return ok, got {t:?}"
        ),
        Ok(other) => panic!("inflateEnd after complete inflate: unexpected return {other:?}"),
        Err(e) => panic!(
            "inflateEnd after complete inflate must return ok, raised {:?}:{:?}",
            e.class, e.value
        ),
    }

    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z)));
}

// ---------------------------------------------------------------------------
// 6. deflateEnd with buffered (unfinished) input raises data_error
// ---------------------------------------------------------------------------

/// `zlib:deflateEnd/1` when there is buffered input that was never flushed with
/// `finish` raises `error:data_error`. OTP NIF source:
///
/// ```c
/// if(res == Z_OK && enif_ioq_size(d->input_queue) > 0) {
///     res = Z_DATA_ERROR;
/// }
/// ```
/// (`erts/emulator/nifs/common/zlib_nif.c:706-708`)
///
/// The data is "buffered" in OTP's input queue when `deflate(Z, Data, none)` is
/// called (flush=none does not consume from the input queue). Calling
/// `deflateEnd` in this state leaves the pending data permanently unflushed.
#[test]
fn deflate_end_with_buffered_input_raises_data_error() {
    let bif = BifTable::new();
    let open_ref = bif.lookup("zlib", "open", 0).expect("zlib:open/0");
    let deflate_init_ref = bif
        .lookup("zlib", "deflateInit", 1)
        .expect("zlib:deflateInit/1");
    let deflate_ref = bif.lookup("zlib", "deflate", 3).expect("zlib:deflate/3");
    let deflate_end_ref = bif
        .lookup("zlib", "deflateEnd", 1)
        .expect("zlib:deflateEnd/1");
    let close_ref = bif.lookup("zlib", "close", 1).expect("zlib:close/1");

    let z = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(deflate_init_ref, std::slice::from_ref(&z)));

    // deflate with flush=none: buffers input, does not produce output.
    let none_atom = atom_term("none");
    ok_term(bif.dispatch(
        deflate_ref,
        &[
            z.clone(),
            Term::binary(b"buffered data".to_vec()),
            none_atom,
        ],
    ));

    // deflateEnd while data is buffered (no finish flush): data_error.
    match bif.dispatch(deflate_end_ref, std::slice::from_ref(&z)) {
        Err(exc) => {
            assert_eq!(
                exc.class.as_str(),
                "error",
                "deflateEnd with buffered input: wrong exception class"
            );
            match exc.value.view() {
                ReprView::Atom(a) => assert_eq!(
                    a.atom().as_str(),
                    "data_error",
                    "deflateEnd with buffered input must raise data_error, got {:?}",
                    a.atom().as_str()
                ),
                other => panic!("deflateEnd with buffered input: non-atom reason: {other:?}"),
            }
        }
        Ok(br) => {
            panic!("deflateEnd with buffered input must raise data_error but returned {br:?}")
        }
    }

    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z)));
}

/// `zlib:deflateEnd/1` on a deflate stream where `deflate(Z, Data, finish)` was
/// already called returns `ok`. Regression guard.
#[test]
fn deflate_end_after_finish_returns_ok() {
    let bif = BifTable::new();
    let open_ref = bif.lookup("zlib", "open", 0).expect("zlib:open/0");
    let deflate_init_ref = bif
        .lookup("zlib", "deflateInit", 1)
        .expect("zlib:deflateInit/1");
    let deflate_ref = bif.lookup("zlib", "deflate", 3).expect("zlib:deflate/3");
    let deflate_end_ref = bif
        .lookup("zlib", "deflateEnd", 1)
        .expect("zlib:deflateEnd/1");
    let close_ref = bif.lookup("zlib", "close", 1).expect("zlib:close/1");

    let z = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(deflate_init_ref, std::slice::from_ref(&z)));

    // deflate with flush=finish: completes the stream.
    let finish_atom = atom_term("finish");
    ok_term(bif.dispatch(
        deflate_ref,
        &[
            z.clone(),
            Term::binary(b"finished data".to_vec()),
            finish_atom,
        ],
    ));

    // deflateEnd after finish: ok.
    let end_result = bif.dispatch(deflate_end_ref, std::slice::from_ref(&z));
    match end_result {
        Ok(BifReturn::Term(t)) => assert!(
            matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "deflateEnd after finish must return ok, got {t:?}"
        ),
        Ok(other) => panic!("deflateEnd after finish: unexpected return {other:?}"),
        Err(e) => panic!(
            "deflateEnd after finish must return ok, raised {:?}:{:?}",
            e.class, e.value
        ),
    }

    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z)));
}
