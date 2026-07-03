//! Differential oracle for the CMAC and Poly1305 MAC types.
//!
//! The committed `crypto_oracle.toml` covers `crypto:mac(hmac, ...)`
//! exhaustively but has zero `cmac` / `poly1305` entries, even though both
//! are advertised by `crypto:supports(macs)`. This file closes that gap with
//! known-answer vectors captured from OTP 29.0.1 (the `mise.toml`-pinned
//! reference) via `escript` + `binary:encode_hex/1`.
//!
//! Crypto is byte-exact: a wrong MAC byte is a silent compatibility break, so
//! these assert the exact OTP-produced bytes.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(s: &str) -> Vec<u8> {
    assert!(s.len().is_multiple_of(2), "odd hex: {s:?}");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex digit"))
        .collect()
}

fn atom(s: &str) -> Term {
    Term::atom(s.parse::<Atom>().expect("valid atom"))
}

fn bin(b: &[u8]) -> Term {
    Term::binary(b.to_vec())
}

fn call(table: &BifTable, args: &[Term]) -> Result<Term, Exception> {
    let bif_ref = table
        .lookup("crypto", "mac", 4)
        .expect("crypto:mac/4 must be registered");
    table.dispatch(bif_ref, args).map(|br| match br {
        NativeOutcome::Return(t) => t,
        _ => unreachable!("crypto:mac/4 is synchronous, non-HO"),
    })
}

fn term_bytes(t: &Term) -> Vec<u8> {
    match t.view() {
        ReprView::Binary(v) => v.to_vec(),
        other => panic!("expected Binary, got {other:?}"),
    }
}

const K16: &[u8] = b"0123456789abcdef";
const K32: &[u8] = b"0123456789abcdef0123456789abcdef";
const DATA: &[u8] = b"The quick brown fox jumps over the lazy dog";

// ---------------------------------------------------------------------------
// CMAC -- AES-CMAC (RFC 4493), KAT vs OTP 29.0.1
// ---------------------------------------------------------------------------

#[test]
fn cmac_matches_otp() {
    let table = BifTable::new();
    // (sub_cipher, key, expected_hex) from OTP `crypto:mac(cmac, Sub, Key, Data)`.
    let cases: &[(&str, &[u8], &str)] = &[
        ("aes_128_cbc", K16, "38cef7fe48d6631669575482020db661"),
        ("aes_256_cbc", K32, "7685318dbe78cad7894155a5c9b298a5"),
    ];
    for (sub, key, expected) in cases {
        let out = call(&table, &[atom("cmac"), atom(sub), bin(key), bin(DATA)])
            .unwrap_or_else(|e| panic!("cmac {sub} raised {:?}", e.value));
        assert_eq!(
            hex(&term_bytes(&out)),
            *expected,
            "crypto:mac(cmac, {sub}, ...) must match OTP 29.0.1"
        );
    }
}

/// OTP rejects `cmac` with an ECB sub-cipher ("Couldn't get mac"); DREAM
/// raises notsup (CMAC requires a CBC-family cipher). Either way it must be an
/// error, never a wrong MAC.
#[test]
fn cmac_ecb_subcipher_errors() {
    let table = BifTable::new();
    let err = call(
        &table,
        &[atom("cmac"), atom("aes_128_ecb"), bin(K16), bin(DATA)],
    )
    .expect_err("cmac over aes_128_ecb must error");
    let _ = err;
}

// ---------------------------------------------------------------------------
// Poly1305 (RFC 8439), KAT vs OTP 29.0.1
// ---------------------------------------------------------------------------

#[test]
fn poly1305_matches_otp() {
    let table = BifTable::new();
    // OTP: crypto:mac(poly1305, K32, Data) -- the mac/3 wrapper passes
    // `undefined` as the SubType into mac/4. The 43-byte message has a partial
    // final block (43 = 2*16 + 11), which is exactly the case the previous
    // `update_padded` implementation got wrong.
    let out = call(
        &table,
        &[atom("poly1305"), atom("undefined"), bin(K32), bin(DATA)],
    )
    .unwrap_or_else(|e| panic!("poly1305 raised {:?}", e.value));
    assert_eq!(
        hex(&term_bytes(&out)),
        "db43e12c7422262b2b1a0d7802892735",
        "crypto:mac(poly1305, ...) must match OTP 29.0.1"
    );
}

/// RFC 8439 Section 2.5.2 canonical Poly1305 test vector, cross-confirmed
/// against OTP 29.0.1. The 34-byte message also has a partial final block.
#[test]
fn poly1305_rfc8439_vector() {
    let table = BifTable::new();
    let key = from_hex("85d6be7857556d337f4452fe42d506a80103808afb0db2fd4abff6af4149f51b");
    let msg = b"Cryptographic Forum Research Group";
    let out = call(
        &table,
        &[atom("poly1305"), atom("undefined"), bin(&key), bin(msg)],
    )
    .unwrap_or_else(|e| panic!("poly1305 raised {:?}", e.value));
    assert_eq!(
        hex(&term_bytes(&out)),
        "a8061dc1305136c6c22b8baf0c0127a9",
        "Poly1305 must match the RFC 8439 Section 2.5.2 test vector"
    );
}

/// Poly1305 demands a 32-byte key; a short key must raise, never produce a
/// wrong MAC. (OTP raises on a bad-length Poly1305 key.)
#[test]
fn poly1305_short_key_errors() {
    let table = BifTable::new();
    let err = call(
        &table,
        &[atom("poly1305"), atom("undefined"), bin(K16), bin(DATA)],
    )
    .expect_err("16-byte Poly1305 key must error");
    let _ = err;
}

// ---------------------------------------------------------------------------
// HMAC over BLAKE2b/BLAKE2s/MD4, KAT vs OTP 29.0.1.
//
// OTP 29's `crypto:mac(hmac, blake2b|blake2s|md4, ...)` produces a MAC (probed
// live), and DREAM advertises all three in `crypto:supports(hashs)`. An earlier
// DREAM version raised `notsup` for these HMAC sub-types -- a claimed-but-broken
// divergence (a `supports`-gated caller would crash where OTP succeeds), now
// fixed. The expected bytes are captured from OTP 29.0.1 with key `K16` over
// `DATA` (the same shape the CMAC vectors use).
// ---------------------------------------------------------------------------

#[test]
fn hmac_blake2_and_md4_match_otp() {
    let table = BifTable::new();
    let cases: &[(&str, &str)] = &[
        (
            "blake2b",
            "3463848ad969a1f05b850f4bcb653916a31205797764d4d669cbaa744ff2fa1d\
             79af0d1c014a0715b38158ab6a40f7edc942639f54ab3c05c194647ee262c79b",
        ),
        (
            "blake2s",
            "d092bb045afca873a43a16502f723a2d0ac2e6d431d689417a4af6571fa6a4c8",
        ),
        ("md4", "5d08e1483bb3877424176307c64dfa85"),
    ];
    for (hash, expected) in cases {
        let out = call(&table, &[atom("hmac"), atom(hash), bin(K16), bin(DATA)])
            .unwrap_or_else(|e| panic!("hmac {hash} raised {:?}", e.value));
        let expected_clean: String = expected.chars().filter(|c| !c.is_whitespace()).collect();
        assert_eq!(
            hex(&term_bytes(&out)),
            expected_clean,
            "crypto:mac(hmac, {hash}, ...) must match OTP 29.0.1"
        );
    }
}
