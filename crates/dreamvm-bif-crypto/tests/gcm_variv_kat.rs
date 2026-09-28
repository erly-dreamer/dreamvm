#![cfg(not(feature = "term-heap-kernel-migration"))]

//! AES-GCM KAT: variable (non-12-byte) IV lengths.
//!
//! BEAM-compat gap: OTP delegates to OpenSSL which calls `EVP_CTRL_GCM_SET_IVLEN`
//! to support arbitrary IV lengths per NIST SP 800-38D Section 7.1. For IV != 96
//! bits the J0 pre-counter block is computed via GHASH rather than the simple
//! IV||0^31||1 concatenation. DREAM previously returned `badarg` unconditionally
//! for any IV length != 12 bytes.
//!
//! ## Reference
//!
//! All expected ciphertext+tag bytes were captured from OTP 29.0.5 (the
//! `mise.toml`-pinned reference) via:
//!
//!   Key128 = <<0,1,2,...,15>>
//!   Key192 = <<0,1,2,...,23>>
//!   Key256 = <<0,1,2,...,31>>
//!   PT     = <<"Hello DREAM!!">>
//!   AAD    = <<"additional data">>
//!
//!   Vectors (hex):
//!     aes_128_gcm IV=8  (zeros): CT=AC8454862B5504ED7CEC49D018  Tag=2AE74BC71BF6CB658943858B14A4ACC4
//!     aes_128_gcm IV=12 (zeros): CT=01B3EB3FF6BBE2DEA6C8374941  Tag=925B7694DA2B5655A8B3485225660838
//!     aes_128_gcm IV=16 (zeros): CT=4873179A849EB025A4704297DD  Tag=673695317227E62DAE0097121E245423
//!     aes_128_gcm IV=24 (zeros): CT=DF761B2EE1FA8794064E609A27  Tag=C020E22D3EC788D8157FBC07A5BB3ECD
//!     aes_128_gcm IV=8  (1..8):  CT=2ABDD127A6E4452AB69325A3EF  Tag=AEE97968443F280E7928D2E233BBF6B2
//!     aes_256_gcm IV=8  (zeros): CT=020CA92F50F54FAE86E08DFA08  Tag=35561C23E33ED28D544565E3F3B48891
//!     aes_192_gcm IV=16 (zeros): CT=E19D1BF96275816867663B82FC  Tag=DD68B8CAF98B6FBBA99DED18CE4BC24A

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn from_hex(s: &str) -> Vec<u8> {
    assert!(s.len().is_multiple_of(2), "odd hex: {s:?}");
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex digit"))
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

fn atom(s: &str) -> Term {
    Term::atom(s.parse::<Atom>().expect("valid atom"))
}

fn bin(b: &[u8]) -> Term {
    Term::binary(b.to_vec())
}

fn unwrap_term(r: Result<NativeOutcome, Exception>) -> Result<Term, Exception> {
    r.map(|br| match br {
        NativeOutcome::Return(t) => t,
        _ => unreachable!("crypto BIFs are synchronous"),
    })
}

fn call_aead_6(
    table: &BifTable,
    cipher: &str,
    key: &[u8],
    iv: &[u8],
    pt: &[u8],
    aad: &[u8],
    enc: bool,
) -> Result<Term, Exception> {
    let bif_ref = table
        .lookup("crypto", "crypto_one_time_aead", 6)
        .expect("crypto:crypto_one_time_aead/6 must be registered");
    unwrap_term(table.dispatch(
        bif_ref,
        &[
            atom(cipher),
            bin(key),
            bin(iv),
            bin(pt),
            bin(aad),
            atom(if enc { "true" } else { "false" }),
        ],
    ))
}

#[allow(clippy::too_many_arguments)]
fn call_aead_7(
    table: &BifTable,
    cipher: &str,
    key: &[u8],
    iv: &[u8],
    ct: &[u8],
    aad: &[u8],
    tag: &[u8],
    enc: bool,
) -> Result<Term, Exception> {
    let bif_ref = table
        .lookup("crypto", "crypto_one_time_aead", 7)
        .expect("crypto:crypto_one_time_aead/7 must be registered");
    unwrap_term(table.dispatch(
        bif_ref,
        &[
            atom(cipher),
            bin(key),
            bin(iv),
            bin(ct),
            bin(aad),
            bin(tag),
            atom(if enc { "true" } else { "false" }),
        ],
    ))
}

fn new_table() -> BifTable {
    BifTable::new()
}

/// Unpack `{CT, Tag}` from a Term::Tuple.
fn unpack_ct_tag(t: &Term) -> (Vec<u8>, Vec<u8>) {
    match t.view() {
        ReprView::Tuple(parts) if parts.len() == 2 => {
            let ct = match parts[0].view() {
                ReprView::Binary(b) => b.to_vec(),
                other => panic!("expected CT binary, got {other:?}"),
            };
            let tag = match parts[1].view() {
                ReprView::Binary(b) => b.to_vec(),
                other => panic!("expected Tag binary, got {other:?}"),
            };
            (ct, tag)
        }
        other => panic!("expected {{CT, Tag}} tuple, got {other:?}"),
    }
}

fn unpack_pt(t: &Term) -> Vec<u8> {
    match t.view() {
        ReprView::Binary(b) => b.to_vec(),
        other => panic!("expected PT binary, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Fixed test inputs (same across all vectors)
// ---------------------------------------------------------------------------

const KEY128: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
const KEY192: [u8; 24] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23,
];
const KEY256: [u8; 32] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
    26, 27, 28, 29, 30, 31,
];
const PT: &[u8] = b"Hello DREAM!!";
const AAD: &[u8] = b"additional data";

// ---------------------------------------------------------------------------
// KAT: aes_128_gcm -- IV=8 bytes (all-zero)
//
// OTP 29.0.5 reference:
//   CT  = AC8454862B5504ED7CEC49D018
//   Tag = 2AE74BC71BF6CB658943858B14A4ACC4
// ---------------------------------------------------------------------------

#[test]
fn aes_128_gcm_iv8_all_zero_encrypt() {
    let table = new_table();
    let iv: [u8; 8] = [0; 8];

    let result = call_aead_6(&table, "aes_128_gcm", &KEY128, &iv, PT, AAD, true);
    let (ct, tag) = unpack_ct_tag(&result.expect("aes_128_gcm IV=8 encrypt must succeed"));

    assert_eq!(
        hex(&ct),
        "AC8454862B5504ED7CEC49D018",
        "aes_128_gcm IV=8 ciphertext mismatch (OTP 29.0.5 reference)"
    );
    assert_eq!(
        hex(&tag),
        "2AE74BC71BF6CB658943858B14A4ACC4",
        "aes_128_gcm IV=8 tag mismatch (OTP 29.0.5 reference)"
    );
}

#[test]
fn aes_128_gcm_iv8_all_zero_decrypt_roundtrip() {
    let table = new_table();
    let iv: [u8; 8] = [0; 8];
    let ct = from_hex("AC8454862B5504ED7CEC49D018");
    let tag = from_hex("2AE74BC71BF6CB658943858B14A4ACC4");

    let result = call_aead_7(&table, "aes_128_gcm", &KEY128, &iv, &ct, AAD, &tag, false);
    let pt_out = unpack_pt(&result.expect("aes_128_gcm IV=8 decrypt must succeed"));

    assert_eq!(
        pt_out, PT,
        "aes_128_gcm IV=8 decrypt round-trip must recover plaintext"
    );
}

// ---------------------------------------------------------------------------
// KAT: aes_128_gcm -- IV=12 bytes (all-zero) -- fast-path regression
//
// OTP 29.0.5 reference:
//   CT  = 01B3EB3FF6BBE2DEA6C8374941
//   Tag = 925B7694DA2B5655A8B3485225660838
// ---------------------------------------------------------------------------

#[test]
fn aes_128_gcm_iv12_fast_path_regression() {
    let table = new_table();
    let iv: [u8; 12] = [0; 12];

    let result = call_aead_6(&table, "aes_128_gcm", &KEY128, &iv, PT, AAD, true);
    let (ct, tag) = unpack_ct_tag(&result.expect("aes_128_gcm IV=12 encrypt must succeed"));

    assert_eq!(
        hex(&ct),
        "01B3EB3FF6BBE2DEA6C8374941",
        "aes_128_gcm IV=12 ciphertext mismatch -- fast-path regressed"
    );
    assert_eq!(
        hex(&tag),
        "925B7694DA2B5655A8B3485225660838",
        "aes_128_gcm IV=12 tag mismatch -- fast-path regressed"
    );
}

// ---------------------------------------------------------------------------
// KAT: aes_128_gcm -- IV=16 bytes (all-zero)
//
// OTP 29.0.5 reference:
//   CT  = 4873179A849EB025A4704297DD
//   Tag = 673695317227E62DAE0097121E245423
// ---------------------------------------------------------------------------

#[test]
fn aes_128_gcm_iv16_encrypt() {
    let table = new_table();
    let iv: [u8; 16] = [0; 16];

    let result = call_aead_6(&table, "aes_128_gcm", &KEY128, &iv, PT, AAD, true);
    let (ct, tag) = unpack_ct_tag(&result.expect("aes_128_gcm IV=16 encrypt must succeed"));

    assert_eq!(
        hex(&ct),
        "4873179A849EB025A4704297DD",
        "aes_128_gcm IV=16 ciphertext mismatch (OTP 29.0.5 reference)"
    );
    assert_eq!(
        hex(&tag),
        "673695317227E62DAE0097121E245423",
        "aes_128_gcm IV=16 tag mismatch (OTP 29.0.5 reference)"
    );
}

#[test]
fn aes_128_gcm_iv16_decrypt_roundtrip() {
    let table = new_table();
    let iv: [u8; 16] = [0; 16];
    let ct = from_hex("4873179A849EB025A4704297DD");
    let tag = from_hex("673695317227E62DAE0097121E245423");

    let result = call_aead_7(&table, "aes_128_gcm", &KEY128, &iv, &ct, AAD, &tag, false);
    let pt_out = unpack_pt(&result.expect("aes_128_gcm IV=16 decrypt must succeed"));

    assert_eq!(
        pt_out, PT,
        "aes_128_gcm IV=16 decrypt round-trip must recover plaintext"
    );
}

// ---------------------------------------------------------------------------
// KAT: aes_128_gcm -- IV=24 bytes (all-zero)
//
// OTP 29.0.5 reference:
//   CT  = DF761B2EE1FA8794064E609A27
//   Tag = C020E22D3EC788D8157FBC07A5BB3ECD
// ---------------------------------------------------------------------------

#[test]
fn aes_128_gcm_iv24_encrypt() {
    let table = new_table();
    let iv: [u8; 24] = [0; 24];

    let result = call_aead_6(&table, "aes_128_gcm", &KEY128, &iv, PT, AAD, true);
    let (ct, tag) = unpack_ct_tag(&result.expect("aes_128_gcm IV=24 encrypt must succeed"));

    assert_eq!(
        hex(&ct),
        "DF761B2EE1FA8794064E609A27",
        "aes_128_gcm IV=24 ciphertext mismatch (OTP 29.0.5 reference)"
    );
    assert_eq!(
        hex(&tag),
        "C020E22D3EC788D8157FBC07A5BB3ECD",
        "aes_128_gcm IV=24 tag mismatch (OTP 29.0.5 reference)"
    );
}

// ---------------------------------------------------------------------------
// KAT: aes_128_gcm -- IV=8 bytes (1..=8, non-zero)
//
// OTP 29.0.5 reference:
//   CT  = 2ABDD127A6E4452AB69325A3EF
//   Tag = AEE97968443F280E7928D2E233BBF6B2
// ---------------------------------------------------------------------------

#[test]
fn aes_128_gcm_iv8_nonzero_encrypt() {
    let table = new_table();
    let iv: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];

    let result = call_aead_6(&table, "aes_128_gcm", &KEY128, &iv, PT, AAD, true);
    let (ct, tag) = unpack_ct_tag(&result.expect("aes_128_gcm IV=8 non-zero encrypt must succeed"));

    assert_eq!(
        hex(&ct),
        "2ABDD127A6E4452AB69325A3EF",
        "aes_128_gcm IV=8 non-zero ciphertext mismatch (OTP 29.0.5 reference)"
    );
    assert_eq!(
        hex(&tag),
        "AEE97968443F280E7928D2E233BBF6B2",
        "aes_128_gcm IV=8 non-zero tag mismatch (OTP 29.0.5 reference)"
    );
}

// ---------------------------------------------------------------------------
// KAT: aes_256_gcm -- IV=8 bytes (all-zero)
//
// OTP 29.0.5 reference:
//   CT  = 020CA92F50F54FAE86E08DFA08
//   Tag = 35561C23E33ED28D544565E3F3B48891
// ---------------------------------------------------------------------------

#[test]
fn aes_256_gcm_iv8_encrypt() {
    let table = new_table();
    let iv: [u8; 8] = [0; 8];

    let result = call_aead_6(&table, "aes_256_gcm", &KEY256, &iv, PT, AAD, true);
    let (ct, tag) = unpack_ct_tag(&result.expect("aes_256_gcm IV=8 encrypt must succeed"));

    assert_eq!(
        hex(&ct),
        "020CA92F50F54FAE86E08DFA08",
        "aes_256_gcm IV=8 ciphertext mismatch (OTP 29.0.5 reference)"
    );
    assert_eq!(
        hex(&tag),
        "35561C23E33ED28D544565E3F3B48891",
        "aes_256_gcm IV=8 tag mismatch (OTP 29.0.5 reference)"
    );
}

// ---------------------------------------------------------------------------
// KAT: aes_192_gcm -- IV=16 bytes (all-zero)
//
// OTP 29.0.5 reference:
//   CT  = E19D1BF96275816867663B82FC
//   Tag = DD68B8CAF98B6FBBA99DED18CE4BC24A
// ---------------------------------------------------------------------------

#[test]
fn aes_192_gcm_iv16_encrypt() {
    let table = new_table();
    let iv: [u8; 16] = [0; 16];

    let result = call_aead_6(&table, "aes_192_gcm", &KEY192, &iv, PT, AAD, true);
    let (ct, tag) = unpack_ct_tag(&result.expect("aes_192_gcm IV=16 encrypt must succeed"));

    assert_eq!(
        hex(&ct),
        "E19D1BF96275816867663B82FC",
        "aes_192_gcm IV=16 ciphertext mismatch (OTP 29.0.5 reference)"
    );
    assert_eq!(
        hex(&tag),
        "DD68B8CAF98B6FBBA99DED18CE4BC24A",
        "aes_192_gcm IV=16 tag mismatch (OTP 29.0.5 reference)"
    );
}

// ---------------------------------------------------------------------------
// Bad-tag rejection: decrypt with wrong tag returns the atom `error`
// (OTP contract: DecryptResult :: OutPlainText | error -- not an exception)
// ---------------------------------------------------------------------------

#[test]
fn aes_128_gcm_iv8_bad_tag_returns_error_atom() {
    let table = new_table();
    let iv: [u8; 8] = [0; 8];
    let ct = from_hex("AC8454862B5504ED7CEC49D018");
    let bad_tag = [0xFFu8; 16]; // wrong tag

    let result = call_aead_7(
        &table,
        "aes_128_gcm",
        &KEY128,
        &iv,
        &ct,
        AAD,
        &bad_tag,
        false,
    );
    let term = result.expect("bad-tag AEAD decrypt returns error atom, not an exception");
    match term.view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "error",
            "bad-tag decrypt must return the atom `error`"
        ),
        other => panic!("expected atom `error`, got {other:?}"),
    }
}
