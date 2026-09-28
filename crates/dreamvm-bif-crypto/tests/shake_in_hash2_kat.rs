#![cfg(not(feature = "term-heap-kernel-migration"))]

//! KAT tests for `crypto:hash/2` with SHAKE128/SHAKE256.
//!
//! ## OTP 29.0.5 behaviour (verified via mise exec erlang -- erl)
//!
//! `crypto:hash(shake128, Data)` is LEGAL in OTP 29.0.5 and produces 16 bytes
//! (128 bits -- the SHAKE128 default). It is equivalent to
//! `crypto:hash_xof(shake128, Data, 128)`.
//!
//! `crypto:hash(shake256, Data)` produces 32 bytes (256 bits), equivalent to
//! `crypto:hash_xof(shake256, Data, 256)`.
//!
//! Both atoms also appear in `crypto:supports(hashs)` in OTP 29.0.5:
//! `[blake2s, blake2b, ..., shake256, shake128, ...]`.
//!
//! DREAM currently raises `error:notsup` for both -- a BEAM-compat gap. The
//! XOF path (`hash_xof/3`) already works correctly; closing this gap routes
//! the `hash/2` + shake atoms to the XOF path with their canonical bit lengths.
//!
//! ## Test vectors -- captured from OTP 29.0.5
//!
//! ```shell
//! mise exec erlang -- erl -noshell -eval '
//! io:format("shake128(abc): ~s~n",
//!     [string:lowercase(binary:encode_hex(crypto:hash(shake128, <<"abc">>)))]),
//! io:format("shake256(abc): ~s~n",
//!     [string:lowercase(binary:encode_hex(crypto:hash(shake256, <<"abc">>)))]),
//! io:format("shake128(empty): ~s~n",
//!     [string:lowercase(binary:encode_hex(crypto:hash(shake128, <<>>)))]),
//! io:format("shake256(empty): ~s~n",
//!     [string:lowercase(binary:encode_hex(crypto:hash(shake256, <<>>)))]),
//! halt(0).'
//! shake128(abc):    5881092dd818bf5cf8a3ddb793fbcba7
//! shake256(abc):    483366601360a8771c6863080cc4114d8db44530f8f1e1ee4f94ea37e78b5739
//! shake128(empty):  7f9c2ba4e88f827d616045507605853e
//! shake256(empty):  46b9dd2b0ba88d13233b3feb743eeb243fcd52ea62b81b82b50c27646ed5762f
//! ```
//!
//! Verified: hash(shake128, X) == hash_xof(shake128, X, 128) for both inputs.
//! Verified: hash(shake256, X) == hash_xof(shake256, X, 256) for both inputs.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprOwned, Term};
use erly_symbols::Atom;

fn atom(s: &str) -> Term {
    Term::atom(s.parse::<Atom>().expect("valid atom"))
}

fn bin(b: &[u8]) -> Term {
    Term::binary(b.to_vec())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn call_hash2(tbl: &BifTable, algo: Term, data: Term) -> Result<Term, dreamvm_error::Exception> {
    let bif_ref = tbl
        .lookup("crypto", "hash", 2)
        .expect("crypto:hash/2 must be registered");
    tbl.dispatch(bif_ref, &[algo, data]).map(|br| match br {
        NativeOutcome::Return(t) => t,
        _ => unreachable!("crypto:hash/2 is synchronous"),
    })
}

fn unwrap_bif(r: Result<NativeOutcome, dreamvm_error::Exception>) -> Term {
    match r {
        Ok(NativeOutcome::Return(t)) => t,
        Ok(_) => unreachable!("unexpected non-Term NativeOutcome"),
        Err(e) => panic!("BIF raised exception: {:?}", e.value),
    }
}

fn call_supports1(tbl: &BifTable, category: &str) -> Vec<String> {
    let bif_ref = tbl
        .lookup("crypto", "supports", 1)
        .expect("crypto:supports/1 must be registered");
    let result = unwrap_bif(tbl.dispatch(bif_ref, &[atom(category)]));
    let mut out = Vec::new();
    let mut cur = result;
    loop {
        match cur.into_repr_owned() {
            ReprOwned::Nil => break,
            ReprOwned::Cons(h, tl) => {
                if let ReprOwned::Atom(a) = h.into_repr_owned() {
                    out.push(a.atom().as_str().to_string());
                }
                cur = tl;
            }
            other => panic!("expected list, got {other:?}"),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// RED tests: these fail before the fix because DREAM raises notsup for
// shake128/shake256 in crypto:hash/2. After the fix they assert the
// OTP 29.0.5 byte-exact output.
// ---------------------------------------------------------------------------

/// `crypto:hash(shake128, <<"abc">>)` returns 16 bytes matching OTP 29.0.5.
///
/// OTP: `crypto:hash(shake128, <<"abc">>) -> <<88,129,9,...>>` (16 bytes).
/// Verified: this equals `crypto:hash_xof(shake128, <<"abc">>, 128)`.
#[test]
fn hash_shake128_abc_kat() {
    let tbl = BifTable::new();
    let result = call_hash2(&tbl, atom("shake128"), bin(b"abc"))
        .expect("crypto:hash(shake128, abc) must succeed (OTP 29.0.5 parity)");
    let bytes = match result.into_repr_owned() {
        ReprOwned::Binary(b) => b,
        other => panic!("expected Binary, got {other:?}"),
    };
    assert_eq!(
        bytes.len(),
        16,
        "shake128 via hash/2 returns 16 bytes (128 bits)"
    );
    // OTP 29.0.5: crypto:hash(shake128, <<"abc">>) in hex
    assert_eq!(
        hex(&bytes),
        "5881092dd818bf5cf8a3ddb793fbcba7",
        "shake128(abc) must match OTP 29.0.5"
    );
}

/// `crypto:hash(shake256, <<"abc">>)` returns 32 bytes matching OTP 29.0.5.
///
/// OTP: `crypto:hash(shake256, <<"abc">>) -> <<72,51,...>>` (32 bytes).
/// Verified: this equals `crypto:hash_xof(shake256, <<"abc">>, 256)`.
#[test]
fn hash_shake256_abc_kat() {
    let tbl = BifTable::new();
    let result = call_hash2(&tbl, atom("shake256"), bin(b"abc"))
        .expect("crypto:hash(shake256, abc) must succeed (OTP 29.0.5 parity)");
    let bytes = match result.into_repr_owned() {
        ReprOwned::Binary(b) => b,
        other => panic!("expected Binary, got {other:?}"),
    };
    assert_eq!(
        bytes.len(),
        32,
        "shake256 via hash/2 returns 32 bytes (256 bits)"
    );
    // OTP 29.0.5: crypto:hash(shake256, <<"abc">>) in hex
    assert_eq!(
        hex(&bytes),
        "483366601360a8771c6863080cc4114d8db44530f8f1e1ee4f94ea37e78b5739",
        "shake256(abc) must match OTP 29.0.5"
    );
}

/// `crypto:hash(shake128, <<>>)` returns 16 bytes matching OTP 29.0.5.
#[test]
fn hash_shake128_empty_kat() {
    let tbl = BifTable::new();
    let result = call_hash2(&tbl, atom("shake128"), bin(b""))
        .expect("crypto:hash(shake128, <<>>) must succeed (OTP 29.0.5 parity)");
    let bytes = match result.into_repr_owned() {
        ReprOwned::Binary(b) => b,
        other => panic!("expected Binary, got {other:?}"),
    };
    assert_eq!(bytes.len(), 16);
    // OTP 29.0.5: crypto:hash(shake128, <<>>) in hex
    assert_eq!(
        hex(&bytes),
        "7f9c2ba4e88f827d616045507605853e",
        "shake128(empty) must match OTP 29.0.5"
    );
}

/// `crypto:hash(shake256, <<>>)` returns 32 bytes matching OTP 29.0.5.
#[test]
fn hash_shake256_empty_kat() {
    let tbl = BifTable::new();
    let result = call_hash2(&tbl, atom("shake256"), bin(b""))
        .expect("crypto:hash(shake256, <<>>) must succeed (OTP 29.0.5 parity)");
    let bytes = match result.into_repr_owned() {
        ReprOwned::Binary(b) => b,
        other => panic!("expected Binary, got {other:?}"),
    };
    assert_eq!(bytes.len(), 32);
    // OTP 29.0.5: crypto:hash(shake256, <<>>) in hex
    assert_eq!(
        hex(&bytes),
        "46b9dd2b0ba88d13233b3feb743eeb243fcd52ea62b81b82b50c27646ed5762f",
        "shake256(empty) must match OTP 29.0.5"
    );
}

/// `crypto:hash(shake128, Data)` equals `crypto:hash_xof(shake128, Data, 128)`.
///
/// Verifying the routing: hash/2 must use the same 128-bit default as the XOF.
#[test]
fn hash_shake128_equals_xof_128_bits() {
    let tbl = BifTable::new();
    let data = bin(b"The quick brown fox jumps over the lazy dog");

    let via_hash =
        call_hash2(&tbl, atom("shake128"), data.clone()).expect("hash(shake128, ...) must succeed");

    let xof_ref = tbl
        .lookup("crypto", "hash_xof", 3)
        .expect("crypto:hash_xof/3 must be registered");
    let via_xof = unwrap_bif(tbl.dispatch(xof_ref, &[atom("shake128"), data, Term::int(128)]));

    let b_hash = match via_hash.into_repr_owned() {
        ReprOwned::Binary(b) => b,
        _ => panic!("expected binary from hash/2"),
    };
    let b_xof = match via_xof.into_repr_owned() {
        ReprOwned::Binary(b) => b,
        _ => panic!("expected binary from hash_xof/3"),
    };
    assert_eq!(
        b_hash, b_xof,
        "hash(shake128, D) must equal hash_xof(shake128, D, 128)"
    );
}

/// `crypto:hash(shake256, Data)` equals `crypto:hash_xof(shake256, Data, 256)`.
#[test]
fn hash_shake256_equals_xof_256_bits() {
    let tbl = BifTable::new();
    let data = bin(b"The quick brown fox jumps over the lazy dog");

    let via_hash =
        call_hash2(&tbl, atom("shake256"), data.clone()).expect("hash(shake256, ...) must succeed");

    let xof_ref = tbl
        .lookup("crypto", "hash_xof", 3)
        .expect("crypto:hash_xof/3 must be registered");
    let via_xof = unwrap_bif(tbl.dispatch(xof_ref, &[atom("shake256"), data, Term::int(256)]));

    let b_hash = match via_hash.into_repr_owned() {
        ReprOwned::Binary(b) => b,
        _ => panic!("expected binary from hash/2"),
    };
    let b_xof = match via_xof.into_repr_owned() {
        ReprOwned::Binary(b) => b,
        _ => panic!("expected binary from hash_xof/3"),
    };
    assert_eq!(
        b_hash, b_xof,
        "hash(shake256, D) must equal hash_xof(shake256, D, 256)"
    );
}

/// `crypto:supports(hashs)` must include `shake128` and `shake256`.
///
/// OTP 29.0.5: `crypto:supports(hashs)` includes `shake128` and `shake256`.
/// DREAM currently omits them -- a gap this commit closes.
#[test]
fn supports_hashs_includes_shake128_and_shake256() {
    let tbl = BifTable::new();
    let advertised = call_supports1(&tbl, "hashs");

    assert!(
        advertised.contains(&"shake128".to_string()),
        "supports(hashs) must include shake128 (OTP 29.0.5 parity); got: {advertised:?}"
    );
    assert!(
        advertised.contains(&"shake256".to_string()),
        "supports(hashs) must include shake256 (OTP 29.0.5 parity); got: {advertised:?}"
    );
}

// ---------------------------------------------------------------------------
// Regression guard: unknown algo in hash/2 still raises notsup
// ---------------------------------------------------------------------------

/// `crypto:hash(blake3, <<>>)` still raises `error:notsup` (blake3 is not
/// a supported algorithm in OTP or DREAM). Guards against accidental
/// over-acceptance in the shake routing.
#[test]
fn hash_unknown_algo_still_notsup_after_shake_routing() {
    let tbl = BifTable::new();
    let result = call_hash2(&tbl, atom("blake3"), bin(b""));
    assert!(result.is_err(), "unknown algo must still raise an error");
}
