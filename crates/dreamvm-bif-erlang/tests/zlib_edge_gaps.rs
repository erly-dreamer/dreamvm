//! Edge-gap differential battery for the `zlib` / checksum surface vs OTP 29.0.5.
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
//! 7. **Dictionary round-trip via `inflate/2`.** After `inflate/2` raises
//!    `error:{need_dictionary, Adler32}`, the caller calls `inflateSetDictionary`
//!    then `inflate(Z, <<>>)`. DREAM previously lost the pending compressed bytes
//!    on the `need_dictionary` exception, so the follow-up inflate produced empty
//!    or wrong output. Fixed by restoring the unconsumed pending bytes to
//!    `is.pending` when `Z_NEED_DICT` fires.
//!
//! 8. **Dictionary round-trip via `safeInflate/2`.** The `safeInflate` path
//!    already stored the pending bytes correctly, but this test guards the
//!    complete flow: `{need_dictionary, Adler, []}` then `inflateSetDictionary`
//!    then `safeInflate(Z, <<>>)` -> `{finished, [Data]}`.
//!
//! 9. **Multi-chunk deflate-then-inflate streaming.** Multiple `deflate(Z, Data,
//!    sync)` calls followed by `deflate(Z, <<>>, finish)`, all chunks
//!    concatenated, inflate round-trips to the original in a single
//!    `inflate(Z, All)` call. Guards the `FlushCompress::Sync` stream-continuity
//!    property.
//!
//! 10. **`deflateReset` / `inflateReset` produce independent streams.** After
//!     reset, the next deflate/inflate operates on a fresh stream; previously
//!     produced output can still be inflated independently.
//!
//! 11. **`deflateParams` mid-stream.** Changing level mid-stream (`sync` flush
//!     then `deflateParams` then `finish`) produces a valid inflatable stream.
//!
//! 12. **WindowBits: raw (negative) and gzip (+16) streaming round-trips.**
//!     `deflateInit/6` with `window_bits = -15` (raw deflate) and `window_bits =
//!     31` (gzip = 16+15) produce streams that inflate back via the matching
//!     `inflateInit/2` window-bits path.
//!
//! 13. **`erlang:crc32_combine/3` and `erlang:adler32_combine/3` exact values.**
//!     The BIF-table dispatch path returns the OTP-golden integers for
//!     `crc32_combine` and `adler32_combine` on a short fixture.
//!
//! All golden values were produced under `mise x erlang@29.0.5 -- escript`.
//! See `tests/oracles/zlib_edge_gaps.txt` for the committed OTP byte streams.

use dreamvm_bif_erlang::BifTable;
use dreamvm_error::{NativeOutcome, YieldingBifStep};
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

fn ok_term(r: NativeOutcome) -> Term {
    match r {
        NativeOutcome::Return(t) => t,
        NativeOutcome::Except(e) => panic!(
            "expected Ok but got exception class={} reason={:?}",
            e.class.as_str(),
            e.value
        ),
        other => panic!("expected a plain Term return, got {other:?}"),
    }
}

fn ok_checksum_term(r: NativeOutcome) -> Term {
    let NativeOutcome::Yielding(mut continuation) = r else {
        return ok_term(r);
    };

    loop {
        assert_eq!(
            continuation.term_roots_mut().count(),
            continuation.term_root_count(),
            "checksum continuation must expose every retained term"
        );
        match continuation.resume() {
            YieldingBifStep::Yielded { reductions } => {
                assert_eq!(
                    reductions, 4_000,
                    "an unfinished CRC32 slice must consume its full bounded turn"
                );
            }
            YieldingBifStep::Complete { result, reductions } => {
                assert!(
                    reductions <= 4_000,
                    "a completing CRC32 slice must stay within one bounded turn"
                );
                return result.unwrap_or_else(|e| {
                    panic!(
                        "expected Ok but got exception class={} reason={:?}",
                        e.class.as_str(),
                        e.value
                    )
                });
            }
        }
    }
}

fn as_int(t: &Term) -> i64 {
    match t.view() {
        ReprView::Int(n) => n,
        other => panic!("expected Int, got {other:?}"),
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
/// OTP 29.0.5 golden (Dict = "the quick brown fox dictionary preset words"):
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
/// OTP 29.0.5 golden over `big_orig`:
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

    let crc_oneshot = as_int(&ok_checksum_term(
        bif.dispatch(crc1_ref, &[Term::binary(orig.clone())]),
    ));
    assert_eq!(crc_oneshot, 2563239793, "crc32 one-shot != OTP golden");

    let crc_a = ok_checksum_term(bif.dispatch(crc1_ref, &[Term::binary(a.to_vec())]));
    let crc_cont = as_int(&ok_checksum_term(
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
/// OTP probe (OTP 29.0.5): `Z = zlib:open(), zlib:close(Z), zlib:close(Z)` ->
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
        NativeOutcome::Except(exc) => {
            assert_eq!(exc.class.as_str(), "error", "double-close class");
            match exc.value.view() {
                ReprView::Atom(a) => {
                    assert_eq!(a.atom().as_str(), "not_initialized", "double-close reason")
                }
                other => panic!("expected not_initialized atom, got {other:?}"),
            }
        }
        br => panic!("double-close must raise, got {br:?}"),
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
        NativeOutcome::Except(exc) => {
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
        br => {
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
        NativeOutcome::Return(t) => assert!(
            matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "inflateEnd after complete inflate must return ok, got {t:?}"
        ),
        other => panic!("inflateEnd after complete inflate: unexpected return {other:?}"),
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
        NativeOutcome::Except(exc) => {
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
        br => {
            panic!("deflateEnd with buffered input must raise data_error but returned {br:?}")
        }
    }

    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z)));
}

// ---------------------------------------------------------------------------
// 7. Dictionary round-trip via inflate/2
// ---------------------------------------------------------------------------

/// Dictionary deflate + inflate/2 round-trip.
///
/// OTP protocol for dictionary-compressed zlib streams:
///   1. `deflateInit(Z)` + `deflateSetDictionary(Z, Dict)` -> returns Adler32.
///   2. `deflate(Z, Input, finish)` -> compressed bytes.
///   3. `inflate(Z2, Compressed)` raises `error:{need_dictionary, Adler32}`.
///   4. `inflateSetDictionary(Z2, Dict)`.
///   5. `inflate(Z2, <<>>)` -> the decompressed input.
///
/// DREAM previously lost the pending compressed bytes when step 3 raised the
/// exception, so step 5 returned empty output (`false` round-trip). Fixed by
/// restoring unconsumed bytes to `is.pending` on `Z_NEED_DICT`.
///
/// OTP source: `erts/emulator/nifs/common/zlib_nif.c` `zlib_codec` inflate
/// path -- input queue is NOT drained on `Z_NEED_DICT`; only header bytes
/// consumed by `inflate()` are gone. `zlib.erl` `inflate/2` propagates the
/// `error:{need_dictionary, Adler32}` exception.
///
/// OTP golden (29.0.5): deflateSetDictionary returns adler32 3561296261 for
/// the HTTP-header dictionary below.
#[test]
fn dictionary_inflate2_roundtrip() {
    let bif = BifTable::new();
    let open_ref = bif.lookup("zlib", "open", 0).expect("zlib:open/0");
    let close_ref = bif.lookup("zlib", "close", 1).expect("zlib:close/1");
    let deflate_init_ref = bif
        .lookup("zlib", "deflateInit", 1)
        .expect("zlib:deflateInit/1");
    let deflate_setdict_ref = bif
        .lookup("zlib", "deflateSetDictionary", 2)
        .expect("zlib:deflateSetDictionary/2");
    let deflate_ref = bif.lookup("zlib", "deflate", 3).expect("zlib:deflate/3");
    let deflate_end_ref = bif
        .lookup("zlib", "deflateEnd", 1)
        .expect("zlib:deflateEnd/1");
    let inflate_init_ref = bif
        .lookup("zlib", "inflateInit", 1)
        .expect("zlib:inflateInit/1");
    let inflate_ref = bif.lookup("zlib", "inflate", 2).expect("zlib:inflate/2");
    let inflate_setdict_ref = bif
        .lookup("zlib", "inflateSetDictionary", 2)
        .expect("zlib:inflateSetDictionary/2");
    let inflate_end_ref = bif
        .lookup("zlib", "inflateEnd", 1)
        .expect("zlib:inflateEnd/1");

    let dict = b"Content-Type: application/json\r\nUser-Agent: test\r\n".to_vec();
    let input = b"Content-Type: application/json\r\nContent-Length: 128\r\n".to_vec();

    // --- Deflate side ---
    let z = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(deflate_init_ref, std::slice::from_ref(&z)));
    let adler = as_int(&ok_term(bif.dispatch(
        deflate_setdict_ref,
        &[z.clone(), Term::binary(dict.clone())],
    ))) as u32;
    // OTP 29.0.5 golden for this specific dictionary.
    assert_eq!(adler, 3561296261, "deflateSetDictionary adler golden");

    let compressed = as_binary(&ok_term(bif.dispatch(
        deflate_ref,
        &[z.clone(), Term::binary(input.clone()), atom_term("finish")],
    )));
    ok_term(bif.dispatch(deflate_end_ref, std::slice::from_ref(&z)));
    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z)));
    assert!(!compressed.is_empty(), "compressed must be non-empty");

    // --- Inflate side ---
    let z2 = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(inflate_init_ref, std::slice::from_ref(&z2)));

    // inflate(Z, Compressed) must raise error:{need_dictionary, Adler32}.
    let r = bif.dispatch(inflate_ref, &[z2.clone(), Term::binary(compressed)]);
    match r {
        NativeOutcome::Except(exc) => {
            assert_eq!(exc.class.as_str(), "error", "need_dict exception class");
            match exc.value.view() {
                ReprView::Tuple(elems) => {
                    assert_eq!(elems.len(), 2, "need_dict tuple arity");
                    match elems[0].view() {
                        ReprView::Atom(a) => {
                            assert_eq!(a.atom().as_str(), "need_dictionary", "need_dict tag atom")
                        }
                        _ => panic!("expected need_dictionary atom, got {:?}", elems[0]),
                    }
                    let got_adler = as_int(&elems[1]) as u32;
                    assert_eq!(
                        got_adler, adler,
                        "need_dict adler must match deflateSetDictionary adler"
                    );
                }
                other => panic!("expected {{need_dictionary, Adler}} tuple, got {other:?}"),
            }
        }
        br => panic!("inflate on dict-compressed must raise need_dictionary, got {br:?}"),
    }

    // inflateSetDictionary + inflate(Z, <<>>) must recover the original input.
    ok_term(bif.dispatch(inflate_setdict_ref, &[z2.clone(), Term::binary(dict)]));
    let out = as_binary(&ok_term(
        bif.dispatch(inflate_ref, &[z2.clone(), Term::binary(vec![])]),
    ));
    assert_eq!(
        out, input,
        "inflate(Z, <<>>) after inflateSetDictionary must recover original input"
    );

    ok_term(bif.dispatch(inflate_end_ref, std::slice::from_ref(&z2)));
    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z2)));
}

// ---------------------------------------------------------------------------
// 8. Dictionary round-trip via safeInflate/2
// ---------------------------------------------------------------------------

/// Dictionary deflate + `safeInflate/2` round-trip.
///
/// `safeInflate` returns `{need_dictionary, Adler32, []}` (not an exception)
/// per OTP's NIF contract. After `inflateSetDictionary`, calling
/// `safeInflate(Z, <<>>)` must return `{finished, [Data]}` with the original
/// plaintext bytes.
///
/// OTP 29.0.5 golden: same dictionary and input as test 7 above.
#[test]
fn dictionary_safe_inflate_roundtrip() {
    let bif = BifTable::new();
    let open_ref = bif.lookup("zlib", "open", 0).expect("zlib:open/0");
    let close_ref = bif.lookup("zlib", "close", 1).expect("zlib:close/1");
    let deflate_init_ref = bif
        .lookup("zlib", "deflateInit", 1)
        .expect("zlib:deflateInit/1");
    let deflate_setdict_ref = bif
        .lookup("zlib", "deflateSetDictionary", 2)
        .expect("zlib:deflateSetDictionary/2");
    let deflate_ref = bif.lookup("zlib", "deflate", 3).expect("zlib:deflate/3");
    let deflate_end_ref = bif
        .lookup("zlib", "deflateEnd", 1)
        .expect("zlib:deflateEnd/1");
    let inflate_init_ref = bif
        .lookup("zlib", "inflateInit", 1)
        .expect("zlib:inflateInit/1");
    let inflate_setdict_ref = bif
        .lookup("zlib", "inflateSetDictionary", 2)
        .expect("zlib:inflateSetDictionary/2");
    let safe_inflate_ref = bif
        .lookup("zlib", "safeInflate", 2)
        .expect("zlib:safeInflate/2");
    let inflate_end_ref = bif
        .lookup("zlib", "inflateEnd", 1)
        .expect("zlib:inflateEnd/1");

    let dict = b"Content-Type: application/json\r\nUser-Agent: test\r\n".to_vec();
    let input = b"Content-Type: application/json\r\nContent-Length: 128\r\n".to_vec();

    // Deflate side (same as test 7).
    let z = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(deflate_init_ref, std::slice::from_ref(&z)));
    ok_term(bif.dispatch(
        deflate_setdict_ref,
        &[z.clone(), Term::binary(dict.clone())],
    ));
    let compressed = as_binary(&ok_term(bif.dispatch(
        deflate_ref,
        &[z.clone(), Term::binary(input.clone()), atom_term("finish")],
    )));
    ok_term(bif.dispatch(deflate_end_ref, std::slice::from_ref(&z)));
    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z)));

    // safeInflate side.
    let z2 = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(inflate_init_ref, std::slice::from_ref(&z2)));

    let r = ok_term(bif.dispatch(safe_inflate_ref, &[z2.clone(), Term::binary(compressed)]));

    // Must be {need_dictionary, Adler32, []} (not an exception).
    let (nd_adler, tag_str) = match r.view() {
        ReprView::Tuple(elems) => {
            assert_eq!(elems.len(), 3, "safeInflate need_dict tuple arity");
            let tag = match elems[0].view() {
                ReprView::Atom(a) => a.atom().as_str().to_string(),
                _ => panic!("expected atom tag, got {:?}", elems[0]),
            };
            let adler = as_int(&elems[1]) as u32;
            (adler, tag)
        }
        other => panic!("expected {{need_dictionary, Adler, []}} tuple, got {other:?}"),
    };
    assert_eq!(tag_str, "need_dictionary", "safeInflate tag");
    assert_eq!(nd_adler, 3561296261, "safeInflate need_dict adler golden");

    // inflateSetDictionary + safeInflate(Z, <<>>) -> {finished, [Data]}.
    ok_term(bif.dispatch(inflate_setdict_ref, &[z2.clone(), Term::binary(dict)]));
    let r2 = ok_term(bif.dispatch(safe_inflate_ref, &[z2.clone(), Term::binary(vec![])]));

    match r2.view() {
        ReprView::Tuple(elems) => {
            assert_eq!(elems.len(), 2, "safeInflate finished arity");
            match elems[0].view() {
                ReprView::Atom(a) => assert_eq!(
                    a.atom().as_str(),
                    "finished",
                    "safeInflate after dict must return finished"
                ),
                _ => panic!("expected finished atom, got {:?}", elems[0]),
            }
            // Collect output from the iolist.
            let mut out = Vec::new();
            collect_iolist(&elems[1], &mut out);
            assert_eq!(
                out, input,
                "safeInflate after dict must recover original input"
            );
        }
        other => panic!("expected {{finished, Output}} from safeInflate, got {other:?}"),
    }

    ok_term(bif.dispatch(inflate_end_ref, std::slice::from_ref(&z2)));
    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z2)));
}

// ---------------------------------------------------------------------------
// 9. Multi-chunk deflate/inflate streaming
// ---------------------------------------------------------------------------

/// Multiple `deflate(Z, Data, sync)` calls produce output that inflates in a
/// single `inflate(Z2, ConcatenatedChunks)` call back to the original.
///
/// This guards the `FlushCompress::Sync` stream-continuity property: each sync
/// chunk must NOT close the stream (that would make the concatenation a broken
/// multi-stream), so the inflater sees one valid stream.
///
/// OTP 29.0.5 oracle: deflate(default) of three 10-byte chunks with sync flush
/// then finish produces ~42 bytes; inflate recovers the 30-byte plaintext.
#[test]
fn multi_chunk_deflate_inflate_roundtrip() {
    let bif = BifTable::new();
    let open_ref = bif.lookup("zlib", "open", 0).expect("zlib:open/0");
    let close_ref = bif.lookup("zlib", "close", 1).expect("zlib:close/1");
    let deflate_init_ref = bif
        .lookup("zlib", "deflateInit", 2)
        .expect("zlib:deflateInit/2");
    let deflate_ref = bif.lookup("zlib", "deflate", 3).expect("zlib:deflate/3");
    let deflate_end_ref = bif
        .lookup("zlib", "deflateEnd", 1)
        .expect("zlib:deflateEnd/1");
    let inflate_init_ref = bif
        .lookup("zlib", "inflateInit", 1)
        .expect("zlib:inflateInit/1");
    let inflate_ref = bif.lookup("zlib", "inflate", 2).expect("zlib:inflate/2");
    let inflate_end_ref = bif
        .lookup("zlib", "inflateEnd", 1)
        .expect("zlib:inflateEnd/1");

    let z = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(deflate_init_ref, &[z.clone(), atom_term("default")]));

    // Three sync-flushed chunks, then a finish.
    let c1 = as_binary(&ok_term(bif.dispatch(
        deflate_ref,
        &[
            z.clone(),
            Term::binary(b"chunk one  ".to_vec()),
            atom_term("sync"),
        ],
    )));
    let c2 = as_binary(&ok_term(bif.dispatch(
        deflate_ref,
        &[
            z.clone(),
            Term::binary(b"chunk two  ".to_vec()),
            atom_term("sync"),
        ],
    )));
    let c3 = as_binary(&ok_term(bif.dispatch(
        deflate_ref,
        &[
            z.clone(),
            Term::binary(b"chunk three".to_vec()),
            atom_term("finish"),
        ],
    )));
    ok_term(bif.dispatch(deflate_end_ref, std::slice::from_ref(&z)));
    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z)));

    // Concatenate all chunks into one stream.
    let mut all = Vec::new();
    all.extend_from_slice(&c1);
    all.extend_from_slice(&c2);
    all.extend_from_slice(&c3);
    assert!(!all.is_empty(), "deflate must produce some output");

    // Inflate the concatenated stream in a single call.
    let z2 = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(inflate_init_ref, std::slice::from_ref(&z2)));
    let decompressed = as_binary(&ok_term(
        bif.dispatch(inflate_ref, &[z2.clone(), Term::binary(all)]),
    ));
    ok_term(bif.dispatch(inflate_end_ref, std::slice::from_ref(&z2)));
    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z2)));

    assert_eq!(
        decompressed,
        b"chunk one  chunk two  chunk three".as_ref(),
        "multi-chunk deflate-inflate round-trip must recover original"
    );
}

// ---------------------------------------------------------------------------
// 10. deflateReset / inflateReset produce independent streams
// ---------------------------------------------------------------------------

/// `deflateReset` followed by a new `deflate(finish)` produces a valid
/// independent stream that inflates independently of the pre-reset data.
///
/// `inflateReset` similarly resets without needing to call `inflateEnd` and
/// `inflateInit` again -- the follow-up inflate recovers a different stream.
///
/// OTP 29.0.5 probe: both calls return `ok`.
#[test]
fn deflate_reset_and_inflate_reset_produce_independent_streams() {
    let bif = BifTable::new();
    let open_ref = bif.lookup("zlib", "open", 0).expect("zlib:open/0");
    let close_ref = bif.lookup("zlib", "close", 1).expect("zlib:close/1");
    let deflate_init_ref = bif
        .lookup("zlib", "deflateInit", 1)
        .expect("zlib:deflateInit/1");
    let deflate_ref = bif.lookup("zlib", "deflate", 3).expect("zlib:deflate/3");
    let deflate_reset_ref = bif
        .lookup("zlib", "deflateReset", 1)
        .expect("zlib:deflateReset/1");
    let deflate_end_ref = bif
        .lookup("zlib", "deflateEnd", 1)
        .expect("zlib:deflateEnd/1");
    let inflate_init_ref = bif
        .lookup("zlib", "inflateInit", 1)
        .expect("zlib:inflateInit/1");
    let inflate_ref = bif.lookup("zlib", "inflate", 2).expect("zlib:inflate/2");
    let inflate_reset_ref = bif
        .lookup("zlib", "inflateReset", 1)
        .expect("zlib:inflateReset/1");
    let inflate_end_ref = bif
        .lookup("zlib", "inflateEnd", 1)
        .expect("zlib:inflateEnd/1");

    let z = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(deflate_init_ref, std::slice::from_ref(&z)));

    // First stream (ignored).
    let _ = ok_term(bif.dispatch(
        deflate_ref,
        &[
            z.clone(),
            Term::binary(b"first stream".to_vec()),
            atom_term("finish"),
        ],
    ));

    // Reset and produce the second stream.
    let reset_result = ok_term(bif.dispatch(deflate_reset_ref, std::slice::from_ref(&z)));
    assert!(
        matches!(reset_result.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
        "deflateReset must return ok"
    );

    let c2 = as_binary(&ok_term(bif.dispatch(
        deflate_ref,
        &[
            z.clone(),
            Term::binary(b"second stream".to_vec()),
            atom_term("finish"),
        ],
    )));
    ok_term(bif.dispatch(deflate_end_ref, std::slice::from_ref(&z)));
    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z)));

    // Inflate the second-stream bytes only -- must recover "second stream".
    let z2 = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(inflate_init_ref, std::slice::from_ref(&z2)));
    let out2 = as_binary(&ok_term(
        bif.dispatch(inflate_ref, &[z2.clone(), Term::binary(c2)]),
    ));
    assert_eq!(
        out2,
        b"second stream".as_ref(),
        "post-deflateReset stream must inflate independently"
    );

    // inflateReset test: compress two independent payloads, inflate each after reset.
    let z3 = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(deflate_init_ref, std::slice::from_ref(&z3)));
    let ca = as_binary(&ok_term(bif.dispatch(
        deflate_ref,
        &[
            z3.clone(),
            Term::binary(b"payload A".to_vec()),
            atom_term("finish"),
        ],
    )));
    ok_term(bif.dispatch(deflate_end_ref, std::slice::from_ref(&z3)));
    ok_term(bif.dispatch(deflate_init_ref, std::slice::from_ref(&z3)));
    let cb = as_binary(&ok_term(bif.dispatch(
        deflate_ref,
        &[
            z3.clone(),
            Term::binary(b"payload B".to_vec()),
            atom_term("finish"),
        ],
    )));
    ok_term(bif.dispatch(deflate_end_ref, std::slice::from_ref(&z3)));
    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z3)));

    // Inflate A, then inflateReset, then inflate B. `z2` is still inflating
    // from the previous block, and `inflateInit` on a live stream raises
    // `already_initialized` (`zlib_nif.c` line 788), so end that stream first
    // -- it reached `Z_STREAM_END`, which is what makes `inflateEnd` return
    // `ok` rather than `data_error`.
    ok_term(bif.dispatch(inflate_end_ref, std::slice::from_ref(&z2)));
    ok_term(bif.dispatch(inflate_init_ref, std::slice::from_ref(&z2)));
    let outa = as_binary(&ok_term(
        bif.dispatch(inflate_ref, &[z2.clone(), Term::binary(ca)]),
    ));
    let reset_result2 = ok_term(bif.dispatch(inflate_reset_ref, std::slice::from_ref(&z2)));
    assert!(
        matches!(reset_result2.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
        "inflateReset must return ok"
    );
    let outb = as_binary(&ok_term(
        bif.dispatch(inflate_ref, &[z2.clone(), Term::binary(cb)]),
    ));

    ok_term(bif.dispatch(inflate_end_ref, std::slice::from_ref(&z2)));
    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z2)));

    assert_eq!(
        outa,
        b"payload A".as_ref(),
        "inflate A must recover payload A"
    );
    assert_eq!(
        outb,
        b"payload B".as_ref(),
        "inflate B after inflateReset must recover payload B"
    );
}

// ---------------------------------------------------------------------------
// 11. deflateParams mid-stream
// ---------------------------------------------------------------------------

/// `deflateParams/3` returns `ok` and changes the level on the LIVE stream, so
/// the pre- and post-params chunks form ONE inflatable stream (matching OTP --
/// its NIF calls the live `deflateParams`). The byte-exact differential against
/// OTP lives in `tests/zlib_deflate_params_oracle.rs`; this guards the
/// behavioural continuity contract:
///   - `deflateParams` returns `ok`
///   - `c1 ++ c2` (the sync chunk + the finish chunk) inflates as ONE stream
///     back to `data1 ++ data2`
///   - `deflateEnd` accepts the stream after the sequence
///
/// OTP 29.0.5 probe: `deflateParams` returns `ok`; the concatenation inflates as
/// one stream.
#[test]
fn deflate_params_mid_stream() {
    let bif = BifTable::new();
    let open_ref = bif.lookup("zlib", "open", 0).expect("zlib:open/0");
    let close_ref = bif.lookup("zlib", "close", 1).expect("zlib:close/1");
    let deflate_init_ref = bif
        .lookup("zlib", "deflateInit", 1)
        .expect("zlib:deflateInit/1");
    let deflate_ref = bif.lookup("zlib", "deflate", 3).expect("zlib:deflate/3");
    let deflate_params_ref = bif
        .lookup("zlib", "deflateParams", 3)
        .expect("zlib:deflateParams/3");
    let deflate_end_ref = bif
        .lookup("zlib", "deflateEnd", 1)
        .expect("zlib:deflateEnd/1");
    let inflate_init_ref = bif
        .lookup("zlib", "inflateInit", 1)
        .expect("zlib:inflateInit/1");
    let inflate_ref = bif.lookup("zlib", "inflate", 2).expect("zlib:inflate/2");
    let inflate_end_ref = bif
        .lookup("zlib", "inflateEnd", 1)
        .expect("zlib:inflateEnd/1");

    let z = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(deflate_init_ref, std::slice::from_ref(&z)));

    let c1 = as_binary(&ok_term(bif.dispatch(
        deflate_ref,
        &[
            z.clone(),
            Term::binary(b"before params change".to_vec()),
            atom_term("sync"),
        ],
    )));

    // deflateParams must return ok.
    let params_result = ok_term(bif.dispatch(
        deflate_params_ref,
        &[
            z.clone(),
            atom_term("best_compression"),
            atom_term("default"),
        ],
    ));
    assert!(
        matches!(params_result.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
        "deflateParams must return ok"
    );

    // Post-params deflate(finish) continues the SAME stream.
    let c2 = as_binary(&ok_term(bif.dispatch(
        deflate_ref,
        &[
            z.clone(),
            Term::binary(b"after params change".to_vec()),
            atom_term("finish"),
        ],
    )));
    ok_term(bif.dispatch(deflate_end_ref, std::slice::from_ref(&z)));
    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z)));

    assert!(!c2.is_empty(), "post-params deflate must produce output");

    // c1 ++ c2 is ONE continuous zlib stream (the param change is mid-stream, not
    // a reset) and inflates back to the full plaintext.
    let mut full = c1;
    full.extend_from_slice(&c2);
    let z2 = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(inflate_init_ref, std::slice::from_ref(&z2)));
    let out = as_binary(&ok_term(
        bif.dispatch(inflate_ref, &[z2.clone(), Term::binary(full)]),
    ));
    ok_term(bif.dispatch(inflate_end_ref, std::slice::from_ref(&z2)));
    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z2)));

    assert_eq!(
        out,
        b"before params changeafter params change".as_ref(),
        "c1 ++ c2 must inflate as one stream to the full plaintext"
    );
}

// ---------------------------------------------------------------------------
// 12. WindowBits: raw (negative) and gzip (+16) streaming round-trips
// ---------------------------------------------------------------------------

/// `deflateInit/6` with `window_bits = -15` (raw deflate, no header) round-
/// trips through `inflateInit/2` with `window_bits = -15`.
///
/// OTP 29.0.5 oracle: gzip magic bytes are 0x1F 0x8B; raw deflate has no header.
#[test]
fn windowbits_raw_deflate_inflate_roundtrip() {
    let bif = BifTable::new();
    let open_ref = bif.lookup("zlib", "open", 0).expect("zlib:open/0");
    let close_ref = bif.lookup("zlib", "close", 1).expect("zlib:close/1");
    let deflate_init_6_ref = bif
        .lookup("zlib", "deflateInit", 6)
        .expect("zlib:deflateInit/6");
    let deflate_ref = bif.lookup("zlib", "deflate", 3).expect("zlib:deflate/3");
    let deflate_end_ref = bif
        .lookup("zlib", "deflateEnd", 1)
        .expect("zlib:deflateEnd/1");
    let inflate_init_2_ref = bif
        .lookup("zlib", "inflateInit", 2)
        .expect("zlib:inflateInit/2");
    let inflate_ref = bif.lookup("zlib", "inflate", 2).expect("zlib:inflate/2");
    let inflate_end_ref = bif
        .lookup("zlib", "inflateEnd", 1)
        .expect("zlib:inflateEnd/1");

    let input = b"test data for raw deflate windowbits -15";

    let z = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(
        deflate_init_6_ref,
        &[
            z.clone(),
            atom_term("default"),
            atom_term("deflated"),
            Term::int(-15), // raw deflate
            Term::int(8),
            atom_term("default"),
        ],
    ));
    let raw_compressed = as_binary(&ok_term(bif.dispatch(
        deflate_ref,
        &[z.clone(), Term::binary(input.to_vec()), atom_term("finish")],
    )));
    ok_term(bif.dispatch(deflate_end_ref, std::slice::from_ref(&z)));
    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z)));

    // Raw deflate stream must NOT start with the zlib magic (0x78) or gzip (0x1F).
    assert!(
        !raw_compressed.is_empty(),
        "raw deflate must produce output"
    );
    assert_ne!(
        raw_compressed[0], 0x78,
        "raw deflate must not have zlib header"
    );
    assert_ne!(
        raw_compressed[0], 0x1F,
        "raw deflate must not have gzip header"
    );

    // inflateInit/2 with window_bits = -15 (raw inflate).
    let z2 = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(inflate_init_2_ref, &[z2.clone(), Term::int(-15)]));
    let out = as_binary(&ok_term(
        bif.dispatch(inflate_ref, &[z2.clone(), Term::binary(raw_compressed)]),
    ));
    ok_term(bif.dispatch(inflate_end_ref, std::slice::from_ref(&z2)));
    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z2)));

    assert_eq!(
        out,
        input.as_ref(),
        "raw deflate round-trip must recover original"
    );
}

/// `deflateInit/6` with `window_bits = 31` (gzip: 16 + 15) round-trips
/// through `inflateInit/2` with `window_bits = 31`.
///
/// The gzip stream must start with bytes 0x1F 0x8B.
#[test]
fn windowbits_gzip_streaming_roundtrip() {
    let bif = BifTable::new();
    let open_ref = bif.lookup("zlib", "open", 0).expect("zlib:open/0");
    let close_ref = bif.lookup("zlib", "close", 1).expect("zlib:close/1");
    let deflate_init_6_ref = bif
        .lookup("zlib", "deflateInit", 6)
        .expect("zlib:deflateInit/6");
    let deflate_ref = bif.lookup("zlib", "deflate", 3).expect("zlib:deflate/3");
    let deflate_end_ref = bif
        .lookup("zlib", "deflateEnd", 1)
        .expect("zlib:deflateEnd/1");
    let inflate_init_2_ref = bif
        .lookup("zlib", "inflateInit", 2)
        .expect("zlib:inflateInit/2");
    let inflate_ref = bif.lookup("zlib", "inflate", 2).expect("zlib:inflate/2");
    let inflate_end_ref = bif
        .lookup("zlib", "inflateEnd", 1)
        .expect("zlib:inflateEnd/1");

    let input = b"test data for gzip streaming window_bits 31";

    let z = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(
        deflate_init_6_ref,
        &[
            z.clone(),
            atom_term("default"),
            atom_term("deflated"),
            Term::int(31), // gzip: 16 + 15
            Term::int(8),
            atom_term("default"),
        ],
    ));
    let gz_compressed = as_binary(&ok_term(bif.dispatch(
        deflate_ref,
        &[z.clone(), Term::binary(input.to_vec()), atom_term("finish")],
    )));
    ok_term(bif.dispatch(deflate_end_ref, std::slice::from_ref(&z)));
    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z)));

    // Gzip magic bytes: 0x1F 0x8B.
    assert!(
        gz_compressed.len() >= 2,
        "gzip must produce at least 2 bytes"
    );
    assert_eq!(gz_compressed[0], 0x1F, "gzip magic byte 0");
    assert_eq!(gz_compressed[1], 0x8B, "gzip magic byte 1");

    // inflateInit/2 with window_bits = 31 (gzip inflate).
    let z2 = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(inflate_init_2_ref, &[z2.clone(), Term::int(31)]));
    let out = as_binary(&ok_term(
        bif.dispatch(inflate_ref, &[z2.clone(), Term::binary(gz_compressed)]),
    ));
    ok_term(bif.dispatch(inflate_end_ref, std::slice::from_ref(&z2)));
    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z2)));

    assert_eq!(
        out,
        input.as_ref(),
        "gzip streaming round-trip must recover original"
    );
}

// ---------------------------------------------------------------------------
// 13. erlang:crc32_combine/3 and erlang:adler32_combine/3 via BIF table
// ---------------------------------------------------------------------------

/// `erlang:crc32_combine/3` via BIF-table dispatch returns the OTP-golden
/// integer. Both the split continuation and the combine paths must agree.
///
/// OTP 29.0.5 golden (<<"hello">> ++ <<" world">>):
///   crc32(<<"hello world">>) = 222957957
///   crc32_combine(crc32(A), crc32(B), byte_size(B)) = 222957957
#[test]
fn crc32_combine_and_adler32_combine_bif_exact() {
    let bif = BifTable::new();
    let crc1_ref = bif.lookup("erlang", "crc32", 1).expect("erlang:crc32/1");
    let crc_combine_ref = bif
        .lookup("erlang", "crc32_combine", 3)
        .expect("erlang:crc32_combine/3");
    let adler1_ref = bif
        .lookup("erlang", "adler32", 1)
        .expect("erlang:adler32/1");
    let adler_combine_ref = bif
        .lookup("erlang", "adler32_combine", 3)
        .expect("erlang:adler32_combine/3");

    let a = Term::binary(b"hello".to_vec());
    let b = Term::binary(b" world".to_vec());

    // crc32_combine
    let crc_a = ok_term(bif.dispatch(crc1_ref, std::slice::from_ref(&a)));
    let crc_b = ok_term(bif.dispatch(crc1_ref, std::slice::from_ref(&b)));
    let combined_crc = as_int(&ok_term(bif.dispatch(
        crc_combine_ref,
        &[crc_a, crc_b, Term::int(6)], // byte_size(" world") = 6
    ))) as u32;
    assert_eq!(
        combined_crc, 222957957,
        "crc32_combine OTP golden for hello + world"
    );

    // adler32_combine
    let adler_a = ok_term(bif.dispatch(adler1_ref, std::slice::from_ref(&a)));
    let adler_b = ok_term(bif.dispatch(adler1_ref, std::slice::from_ref(&b)));
    let combined_adler = as_int(&ok_term(
        bif.dispatch(adler_combine_ref, &[adler_a, adler_b, Term::int(6)]),
    )) as u32;
    assert_eq!(
        combined_adler, 436929629,
        "adler32_combine OTP golden for hello + world"
    );
}

// ---------------------------------------------------------------------------
// Helper: collect output from a safeInflate iolist into a Vec<u8>
// ---------------------------------------------------------------------------

fn collect_iolist(term: &Term, out: &mut Vec<u8>) {
    let mut cursor = term;
    loop {
        match cursor.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                if let ReprView::Binary(b) = cell_h.view() {
                    out.extend_from_slice(b);
                }
                cursor = cell_t;
            }
            ReprView::Binary(b) => {
                out.extend_from_slice(b);
                break;
            }
            _ => break,
        }
    }
}

/// `zlib:deflateEnd/1` on a deflate stream where `deflate(Z, Data, finish)` was
/// `zlib:set_controlling_process/2` returns `ok` for a valid stream + pid,
/// and raises `error:badarg` for a non-pid second argument.
///
/// OTP implements this via a C NIF (`set_controller_nif/2`). DREAM must
/// intercept `zlib:set_controlling_process/2` directly as a BIF so that the
/// Erlang-bytecode stub (which calls `erlang:nif_error(undef)`) is never
/// reached. Before the fix, DREAM raised `error:undef` on every call.
///
/// OTP probe (29.0.5):
/// ```erlang
/// Z = zlib:open(),
/// ok = zlib:set_controlling_process(Z, self()),       %% -> ok
/// ok = zlib:close(Z),
/// ok = zlib:set_controlling_process(Z, self()),       %% -> ok after close too
/// try zlib:set_controlling_process(Z, not_a_pid)      %% -> error:badarg
/// catch error:badarg -> ok end.
/// ```
#[test]
fn set_controlling_process_returns_ok_for_valid_args() {
    let bif = BifTable::new();
    let open_ref = bif.lookup("zlib", "open", 0).expect("zlib:open/0");
    let close_ref = bif.lookup("zlib", "close", 1).expect("zlib:close/1");
    let set_ctrl_ref = bif
        .lookup("zlib", "set_controlling_process", 2)
        .expect("zlib:set_controlling_process/2 must be in BifTable");

    // A minimal valid pid -- node nonode@nohost, serial 0, id 1, creation 0.
    let pid_term = {
        let node_atom = "nonode@nohost"
            .parse::<erly_symbols::Atom>()
            .expect("valid atom");
        let inner_pid = erly_symbols::Pid::new(node_atom, 1, 0, 0);
        Term::from(dreamvm_term::Pid::external(inner_pid))
    };

    let z = ok_term(bif.dispatch(open_ref, &[]));

    // set_controlling_process on an open stream -> ok.
    let r1 = bif.dispatch(set_ctrl_ref, &[z.clone(), pid_term.clone()]);
    match r1 {
        NativeOutcome::Return(t) => assert!(
            matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "set_controlling_process on open stream must return ok, got {t:?}"
        ),
        other => panic!("unexpected NativeOutcome: {other:?}"),
    }

    // close the stream, then call again -- OTP returns ok even after close
    // (the NIF sees the resource as already reaped and still returns ok).
    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z)));
    let r2 = bif.dispatch(set_ctrl_ref, &[z.clone(), pid_term]);
    match r2 {
        NativeOutcome::Return(t) => assert!(
            matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "set_controlling_process after close must return ok (OTP does), got {t:?}"
        ),
        other => panic!("unexpected NativeOutcome after close: {other:?}"),
    }

    // Non-pid second argument -> error:badarg.
    let z2 = ok_term(bif.dispatch(open_ref, &[]));
    let r3 = bif.dispatch(set_ctrl_ref, &[z2.clone(), atom_term("not_a_pid")]);
    match r3 {
        NativeOutcome::Except(e) => {
            assert_eq!(
                e.class.as_str(),
                "error",
                "non-pid arg must raise error:badarg, got class {:?}",
                e.class.as_str()
            );
            match e.value.view() {
                ReprView::Atom(a) => assert_eq!(
                    a.atom().as_str(),
                    "badarg",
                    "non-pid arg must raise error:badarg, got error:{:?}",
                    a.atom().as_str()
                ),
                other => panic!("expected atom reason, got {other:?}"),
            }
        }
        other => panic!("non-pid arg should raise error:badarg but succeeded: {other:?}"),
    }
    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z2)));
}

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
        NativeOutcome::Return(t) => assert!(
            matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "deflateEnd after finish must return ok, got {t:?}"
        ),
        other => panic!("deflateEnd after finish: unexpected return {other:?}"),
    }

    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z)));
}

// ---------------------------------------------------------------------------
// N. zlib:set_controlling_process/2 + the not_on_controlling_process contract
// ---------------------------------------------------------------------------

use dreamvm_resources::async_bif::{clear_current_pid, set_current_pid};
use dreamvm_term::Pid;

/// A distinct local pid (`nonode@nohost`, serial `n`).
fn test_pid(n: u32) -> Pid {
    let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("node atom");
    Pid::external(erly_symbols::Pid::new(node, n, 0, 0))
}

/// Assert a dispatch returned `error:not_on_controlling_process`.
fn assert_not_on_controlling_process(outcome: NativeOutcome, ctx: &str) {
    match outcome {
        NativeOutcome::Except(exc) => {
            assert_eq!(exc.class.as_str(), "error", "{ctx}: class");
            match exc.value.view() {
                ReprView::Atom(a) => assert_eq!(
                    a.atom().as_str(),
                    "not_on_controlling_process",
                    "{ctx}: reason"
                ),
                other => panic!("{ctx}: expected not_on_controlling_process atom, got {other:?}"),
            }
        }
        other => panic!("{ctx}: expected an exception, got {other:?}"),
    }
}

/// The zlib controlling-process contract, differentially verified against OTP
/// 29.0.5 (`zprobe.erl`): the owner recorded at `open/0` gates every stream op;
/// a non-owner raises `error:not_on_controlling_process`;
/// `set_controlling_process/2` transfers the right, after which the original
/// owner loses access; a bad second arg is `badarg`; and the transfer works even
/// after `close/1`.
///
/// The scheduler stamps the running pid via `set_current_pid` before driving a
/// process; this test drives the same attribution API off-slot so the exact
/// dispatch path (`BifTable::dispatch` + `owning_pid_attribution`) is exercised.
#[test]
fn zlib_controlling_process_contract() {
    let bif = BifTable::new();
    let open_ref = bif.lookup("zlib", "open", 0).expect("zlib:open/0");
    let init_ref = bif
        .lookup("zlib", "deflateInit", 1)
        .expect("zlib:deflateInit/1");
    let close_ref = bif.lookup("zlib", "close", 1).expect("zlib:close/1");
    let scp_ref = bif
        .lookup("zlib", "set_controlling_process", 2)
        .expect("zlib:set_controlling_process/2");

    let owner = test_pid(1001);
    let other = test_pid(1002);
    let owner_t = Term::from(owner.clone());
    let other_t = Term::from(other.clone());

    // Owner opens the stream: the creating process becomes the controller.
    set_current_pid(owner.clone());
    let z = ok_term(bif.dispatch(open_ref, &[]));

    // Owner may set the controller to itself -> ok.
    let self_set = ok_term(bif.dispatch(scp_ref, &[z.clone(), owner_t.clone()]));
    assert!(
        matches!(self_set.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
        "owner self-set must be ok, got {self_set:?}"
    );

    // A non-owner may not operate on the stream, nor transfer it.
    set_current_pid(other.clone());
    assert_not_on_controlling_process(
        bif.dispatch(init_ref, std::slice::from_ref(&z)),
        "deflateInit by non-owner",
    );
    assert_not_on_controlling_process(
        bif.dispatch(scp_ref, &[z.clone(), other_t.clone()]),
        "set_controlling_process by non-owner",
    );

    // Bad second arg (not a pid) is badarg -- and OTP evaluates that badarg
    // BEFORE the controller check, so it wins even for a non-owner caller.
    match bif.dispatch(scp_ref, &[z.clone(), atom_term("not_a_pid")]) {
        NativeOutcome::Except(exc) => assert_eq!(exc.class.as_str(), "error"),
        other => panic!("bad-pid arg must raise, got {other:?}"),
    }

    // The owner transfers control to `other`; now `other` is the controller and
    // the original owner loses access.
    set_current_pid(owner.clone());
    ok_term(bif.dispatch(scp_ref, &[z.clone(), other_t.clone()]));
    assert_not_on_controlling_process(
        bif.dispatch(init_ref, std::slice::from_ref(&z)),
        "original owner after transfer",
    );

    // The new controller may operate on and close the stream.
    set_current_pid(other.clone());
    ok_term(bif.dispatch(init_ref, std::slice::from_ref(&z)));
    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z)));

    // set_controlling_process succeeds even after close (the resource term is
    // still resolvable; OTP returns ok).
    let after_close = ok_term(bif.dispatch(scp_ref, &[z.clone(), other_t.clone()]));
    assert!(
        matches!(after_close.view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
        "set_controlling_process after close must be ok, got {after_close:?}"
    );

    clear_current_pid();
}

// ---------------------------------------------------------------------------
// 15. Streaming results are iolists, and misuse is named rather than silent
// ---------------------------------------------------------------------------

/// The reason atom of an `error`-class exception, or a panic naming what came
/// back instead.
fn error_reason(outcome: NativeOutcome, what: &str) -> String {
    match outcome {
        NativeOutcome::Except(exc) => {
            assert_eq!(exc.class.as_str(), "error", "{what}: wrong exception class");
            match exc.value.view() {
                ReprView::Atom(a) => a.atom().as_str().to_owned(),
                other => panic!("{what}: non-atom reason {other:?}"),
            }
        }
        NativeOutcome::Return(t) => panic!("{what}: expected a raise, got {t:?}"),
        other => panic!("{what}: expected a raise, got {other:?}"),
    }
}

/// `zlib:deflate/2,3` and `inflate/2,3` are documented to return `iolist()`,
/// and the suite asserts the type directly (`?m(L when is_list(L), ...)`,
/// `?m([B] when is_binary(B), ...)`). DREAM returned the bare binary, which
/// broke every caller that iterates the result or hands it to
/// `list_to_binary/1` -- `zlib_SUITE:zip_usage` fails with exactly that
/// `badarg`.
///
/// OTP 29.0.5:
///   zlib:deflate(Z, <<"hello world hello world">>, finish) -> [<<120,156,...>>]
///   zlib:inflate(Z, zlib:compress(<<"...">>))              -> [<<"...">>]
#[test]
fn streaming_results_are_iolists() {
    let bif = BifTable::new();
    let open_ref = bif.lookup("zlib", "open", 0).expect("zlib:open/0");
    let close_ref = bif.lookup("zlib", "close", 1).expect("zlib:close/1");
    let deflate_init_ref = bif
        .lookup("zlib", "deflateInit", 1)
        .expect("zlib:deflateInit/1");
    let deflate_ref = bif.lookup("zlib", "deflate", 3).expect("zlib:deflate/3");
    let inflate_init_ref = bif
        .lookup("zlib", "inflateInit", 1)
        .expect("zlib:inflateInit/1");
    let inflate_ref = bif.lookup("zlib", "inflate", 2).expect("zlib:inflate/2");

    let payload = b"hello world hello world".to_vec();

    let z = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(deflate_init_ref, std::slice::from_ref(&z)));
    let compressed = ok_term(bif.dispatch(
        deflate_ref,
        &[
            z.clone(),
            Term::binary(payload.clone()),
            atom_term("finish"),
        ],
    ));
    // A proper list of exactly one binary, not a binary.
    match compressed.view() {
        ReprView::Cons(head, tail) => {
            assert!(
                matches!(head.view(), ReprView::Binary(b) if !b.is_empty()),
                "deflate must yield a non-empty binary chunk, got {head:?}"
            );
            assert!(
                matches!(tail.view(), ReprView::Nil),
                "deflate output must be a proper list, got tail {tail:?}"
            );
        }
        other => panic!("deflate must return an iolist, got {other:?}"),
    }
    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z)));

    let compressed_bytes = as_binary(&compressed);
    let z2 = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(inflate_init_ref, std::slice::from_ref(&z2)));
    let inflated =
        ok_term(bif.dispatch(inflate_ref, &[z2.clone(), Term::binary(compressed_bytes)]));
    assert!(
        matches!(inflated.view(), ReprView::Cons(_, _)),
        "inflate must return an iolist, got {inflated:?}"
    );
    assert_eq!(as_binary(&inflated), payload);
    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z2)));
}

/// Corrupt or truncated one-shot input raises `data_error`; it never answers
/// the bytes decoded so far. `zlib:uncompress/1` refuses anything under eight
/// bytes outright, and both one-shots finish with `inflateEnd/1`, which raises
/// unless the stream reached `Z_STREAM_END`. DREAM answered `<<>>`, which turns
/// corrupt input into empty output -- indistinguishable from a legitimately
/// empty payload.
///
/// OTP 29.0.5: every call below raises `error:data_error`.
#[test]
fn one_shot_decompress_refuses_incomplete_input() {
    let bif = BifTable::new();
    let uncompress_ref = bif
        .lookup("zlib", "uncompress", 1)
        .expect("zlib:uncompress/1");
    let unzip_ref = bif.lookup("zlib", "unzip", 1).expect("zlib:unzip/1");

    for bytes in [
        vec![],
        vec![120],
        vec![120, 156],
        vec![120, 156, 3],
        vec![120, 156, 3, 0],
        vec![171, 171, 171, 171, 171],
        vec![0, 156, 3, 0, 0, 0, 0, 1],
    ] {
        assert_eq!(
            error_reason(
                bif.dispatch(uncompress_ref, &[Term::binary(bytes.clone())]),
                "uncompress",
            ),
            "data_error",
            "uncompress({bytes:?})"
        );
    }
    assert_eq!(
        error_reason(
            bif.dispatch(unzip_ref, &[Term::binary(Vec::new())]),
            "unzip"
        ),
        "data_error",
        "unzip(<<>>)"
    );
}

/// Misuse is named rather than reported as a bare `badarg` or accepted.
///
/// OTP 29.0.5 (`zlib_nif.c` lines 619, 788 and the dictionary entry points):
///   inflateInit on a live stream            -> error:already_initialized
///   inflateSetDictionary out of sequence     -> error:stream_error
///   deflateSetDictionary after input was fed -> error:stream_error
#[test]
fn stream_misuse_raises_the_named_reason() {
    let bif = BifTable::new();
    let open_ref = bif.lookup("zlib", "open", 0).expect("zlib:open/0");
    let close_ref = bif.lookup("zlib", "close", 1).expect("zlib:close/1");
    let inflate_init_ref = bif
        .lookup("zlib", "inflateInit", 1)
        .expect("zlib:inflateInit/1");
    let inflate_set_dict_ref = bif
        .lookup("zlib", "inflateSetDictionary", 2)
        .expect("zlib:inflateSetDictionary/2");
    let deflate_init_ref = bif
        .lookup("zlib", "deflateInit", 1)
        .expect("zlib:deflateInit/1");
    let deflate_ref = bif.lookup("zlib", "deflate", 3).expect("zlib:deflate/3");
    let deflate_set_dict_ref = bif
        .lookup("zlib", "deflateSetDictionary", 2)
        .expect("zlib:deflateSetDictionary/2");

    let z = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(inflate_init_ref, std::slice::from_ref(&z)));
    assert_eq!(
        error_reason(
            bif.dispatch(inflate_init_ref, std::slice::from_ref(&z)),
            "second inflateInit",
        ),
        "already_initialized"
    );
    assert_eq!(
        error_reason(
            bif.dispatch(
                inflate_set_dict_ref,
                &[z.clone(), Term::binary(b"abc".to_vec())],
            ),
            "inflateSetDictionary out of sequence",
        ),
        "stream_error"
    );
    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z)));

    let z2 = ok_term(bif.dispatch(open_ref, &[]));
    ok_term(bif.dispatch(deflate_init_ref, std::slice::from_ref(&z2)));
    // Before any input the dictionary is accepted and answers its Adler-32.
    assert!(matches!(
        ok_term(bif.dispatch(
            deflate_set_dict_ref,
            &[z2.clone(), Term::binary(b"abc".to_vec())],
        ))
        .view(),
        ReprView::Int(_)
    ));
    ok_term(bif.dispatch(
        deflate_ref,
        &[
            z2.clone(),
            Term::binary(b"some input".to_vec()),
            atom_term("none"),
        ],
    ));
    assert_eq!(
        error_reason(
            bif.dispatch(
                deflate_set_dict_ref,
                &[z2.clone(), Term::binary(b"abc".to_vec())],
            ),
            "deflateSetDictionary after input",
        ),
        "stream_error"
    );
    assert_eq!(
        error_reason(
            bif.dispatch(deflate_init_ref, std::slice::from_ref(&z2)),
            "second deflateInit",
        ),
        "already_initialized"
    );
    ok_term(bif.dispatch(close_ref, std::slice::from_ref(&z2)));
}
