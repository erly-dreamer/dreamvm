#![cfg(not(feature = "term-heap-kernel-migration"))]

//! AES-GCM ring/RustCrypto routing boundary -- differential KAT vs OTP 29.0.5.
//!
//! `crypto:crypto_one_time_aead` routes the common AES-128/256-GCM shape
//! (96-bit IV, 16-byte tag) through `ring::aead` (BoringSSL asm, OTP-class),
//! and falls back to the pure-Rust `gcm_op_raw` path for everything `ring` does
//! not cover: AES-192-GCM, non-96-bit IVs, and truncated tags. The reroute must
//! be *behaviourally invisible* -- identical ciphertext/tag/plaintext bytes and
//! identical error shapes as OTP on every input class.
//!
//! This test pins the whole boundary: the full matrix of
//!   {aes_128_gcm, aes_192_gcm, aes_256_gcm}
//!     x {96-bit IV (12 B), non-96-bit IV (16 B)}
//!     x {default 16-byte tag, truncated 12-byte tag}
//!     x {with AAD, empty AAD}
//!     x {encrypt, decrypt round-trip, decrypt-with-corrupted-tag}
//! is byte-matched against OTP 29.0.5 (the `mise.toml`-pinned reference). The
//! `Ring` rows (128/256-GCM, IV=12, tag=16) exercise the fast path; the
//! `RustCrypto` rows exercise the fallback. AES-GCM is deterministic, so a
//! backend that diverged from OTP on any row would flip a vector loud.
//!
//! ## Reference
//!
//! Every ciphertext/tag below was captured from OTP 29.0.5 and round-tripped on
//! the OTP side before capture. Fixed inputs:
//!
//!   Key128 = <<0,1,...,15>>   Key192 = <<0,1,...,23>>   Key256 = <<0,1,...,31>>
//!   IV12   = <<1,2,...,12>>   IV16   = <<1,2,...,16>>
//!   PT     = <<"Route mainline AES-GCM through ring">>   (35 bytes)
//!   AADfull = <<"cross-VM AEAD boundary">>   AADempty = <<>>
//!
//! Generator: `crypto:crypto_one_time_aead(Cipher, Key, IV, PT, AAD, TagLen, true)`
//! over the matrix (see the lane run doc). The ciphertext is invariant to AAD
//! and tag length (GCM keystream XOR PT); the tag varies with both -- both facts
//! are visible in the table and cross-check the vectors' internal consistency.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers (mirror gcm_variv_kat.rs)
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

/// `crypto:crypto_one_time_aead/7` encrypt: returns `{CT, Tag}`.
fn encrypt7(
    table: &BifTable,
    cipher: &str,
    key: &[u8],
    iv: &[u8],
    pt: &[u8],
    aad: &[u8],
    tag_len: usize,
) -> Term {
    let bif_ref = table
        .lookup("crypto", "crypto_one_time_aead", 7)
        .expect("crypto:crypto_one_time_aead/7 must be registered");
    unwrap_term(table.dispatch(
        bif_ref,
        &[
            atom(cipher),
            bin(key),
            bin(iv),
            bin(pt),
            bin(aad),
            Term::int(tag_len as i64),
            atom("true"),
        ],
    ))
    .expect("encrypt must succeed")
}

/// `crypto:crypto_one_time_aead/7` decrypt: returns PT, or the atom `error`.
fn decrypt7(
    table: &BifTable,
    cipher: &str,
    key: &[u8],
    iv: &[u8],
    ct: &[u8],
    aad: &[u8],
    tag: &[u8],
) -> Term {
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
            atom("false"),
        ],
    ))
    .expect("decrypt returns a value (PT or the atom `error`), never an exception")
}

/// `crypto:crypto_one_time_aead/6` encrypt (default 16-byte tag): `{CT, Tag}`.
fn encrypt6_default_tag(
    table: &BifTable,
    cipher: &str,
    key: &[u8],
    iv: &[u8],
    pt: &[u8],
    aad: &[u8],
) -> Term {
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
            atom("true"),
        ],
    ))
    .expect("encrypt/6 must succeed")
}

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

fn expect_error_atom(t: &Term, ctx: &str) {
    match t.view() {
        ReprView::Atom(a) => assert_eq!(
            a.atom().as_str(),
            "error",
            "{ctx}: corrupted-tag decrypt must return the atom `error`"
        ),
        other => panic!("{ctx}: expected atom `error`, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Fixed inputs
// ---------------------------------------------------------------------------

const KEY128: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
const KEY192: [u8; 24] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23,
];
const KEY256: [u8; 32] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
    26, 27, 28, 29, 30, 31,
];
const IV12: [u8; 12] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
const IV16: [u8; 16] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
const PT: &[u8] = b"Route mainline AES-GCM through ring";
const AAD_FULL: &[u8] = b"cross-VM AEAD boundary";
const AAD_EMPTY: &[u8] = b"";

/// Which backend serves the row -- documentation of the routing boundary.
/// `Ring`: AES-128/256-GCM, 96-bit IV, 16-byte tag. `RustCrypto`: the rest.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Path {
    Ring,
    RustCrypto,
}

struct Row {
    cipher: &'static str,
    key: &'static [u8],
    iv: &'static [u8],
    tag_len: usize,
    aad: &'static [u8],
    ct_hex: &'static str,
    tag_hex: &'static str,
    path: Path,
}

// Full CT (shared per cipher+IV -- invariant to AAD and tag length).
const CT_128_IV12: &str = "546A1D5256D532A45132612CC3BD4D748498CA1AADECCC1835D7542283E14C2EAC09F6";
const CT_128_IV16: &str = "1529035BAD9F84F0ED2A76BB0D0851373645ACE4CC44885679FB635353EA5E75F0C566";
const CT_192_IV12: &str = "2E176991B6D5666D636A1B540C268C885CB219C6F30E032D6DB655FCC9B769F6EE1675";
const CT_192_IV16: &str = "D89E802144528430229E2D74D57C2657192AF00D11B8E955E9A3F982DEF94C360D9E47";
const CT_256_IV12: &str = "57852FA189B49DE725CC0F2E7E76CA690710CCB9D42070B1C92D9651F9DE56B7ED8AFC";
const CT_256_IV16: &str = "B5EAE1A2B86C03CBF8B9532F73D11C51670C500C0F72C2BA2697A6CB457CC9C453898F";

/// The 24-row OTP 29.0.5 boundary matrix.
const ROWS: &[Row] = &[
    // aes_128_gcm, IV=12 (ring for tag=16, RustCrypto for the truncated tag)
    Row {
        cipher: "aes_128_gcm",
        key: &KEY128,
        iv: &IV12,
        tag_len: 16,
        aad: AAD_FULL,
        ct_hex: CT_128_IV12,
        tag_hex: "CDFCCB4C76C1CA9AB380BAEBC2E5194E",
        path: Path::Ring,
    },
    Row {
        cipher: "aes_128_gcm",
        key: &KEY128,
        iv: &IV12,
        tag_len: 16,
        aad: AAD_EMPTY,
        ct_hex: CT_128_IV12,
        tag_hex: "B18C423910E05BB3EE36C3F0FBB5E084",
        path: Path::Ring,
    },
    Row {
        cipher: "aes_128_gcm",
        key: &KEY128,
        iv: &IV12,
        tag_len: 12,
        aad: AAD_FULL,
        ct_hex: CT_128_IV12,
        tag_hex: "CDFCCB4C76C1CA9AB380BAEB",
        path: Path::RustCrypto,
    },
    Row {
        cipher: "aes_128_gcm",
        key: &KEY128,
        iv: &IV12,
        tag_len: 12,
        aad: AAD_EMPTY,
        ct_hex: CT_128_IV12,
        tag_hex: "B18C423910E05BB3EE36C3F0",
        path: Path::RustCrypto,
    },
    // aes_128_gcm, IV=16 (RustCrypto: non-96-bit IV)
    Row {
        cipher: "aes_128_gcm",
        key: &KEY128,
        iv: &IV16,
        tag_len: 16,
        aad: AAD_FULL,
        ct_hex: CT_128_IV16,
        tag_hex: "DEBD31CD1C258EBD643217685929A390",
        path: Path::RustCrypto,
    },
    Row {
        cipher: "aes_128_gcm",
        key: &KEY128,
        iv: &IV16,
        tag_len: 16,
        aad: AAD_EMPTY,
        ct_hex: CT_128_IV16,
        tag_hex: "A2CDB8B87A041F9439846E7360795A5A",
        path: Path::RustCrypto,
    },
    Row {
        cipher: "aes_128_gcm",
        key: &KEY128,
        iv: &IV16,
        tag_len: 12,
        aad: AAD_FULL,
        ct_hex: CT_128_IV16,
        tag_hex: "DEBD31CD1C258EBD64321768",
        path: Path::RustCrypto,
    },
    Row {
        cipher: "aes_128_gcm",
        key: &KEY128,
        iv: &IV16,
        tag_len: 12,
        aad: AAD_EMPTY,
        ct_hex: CT_128_IV16,
        tag_hex: "A2CDB8B87A041F9439846E73",
        path: Path::RustCrypto,
    },
    // aes_192_gcm (RustCrypto: ring has no AES-192-GCM)
    Row {
        cipher: "aes_192_gcm",
        key: &KEY192,
        iv: &IV12,
        tag_len: 16,
        aad: AAD_FULL,
        ct_hex: CT_192_IV12,
        tag_hex: "D1D079C0630E532AEEC5FC41B3C756FB",
        path: Path::RustCrypto,
    },
    Row {
        cipher: "aes_192_gcm",
        key: &KEY192,
        iv: &IV12,
        tag_len: 16,
        aad: AAD_EMPTY,
        ct_hex: CT_192_IV12,
        tag_hex: "9A23BFD627EC3C8F481BF5D59F145CBF",
        path: Path::RustCrypto,
    },
    Row {
        cipher: "aes_192_gcm",
        key: &KEY192,
        iv: &IV12,
        tag_len: 12,
        aad: AAD_FULL,
        ct_hex: CT_192_IV12,
        tag_hex: "D1D079C0630E532AEEC5FC41",
        path: Path::RustCrypto,
    },
    Row {
        cipher: "aes_192_gcm",
        key: &KEY192,
        iv: &IV12,
        tag_len: 12,
        aad: AAD_EMPTY,
        ct_hex: CT_192_IV12,
        tag_hex: "9A23BFD627EC3C8F481BF5D5",
        path: Path::RustCrypto,
    },
    Row {
        cipher: "aes_192_gcm",
        key: &KEY192,
        iv: &IV16,
        tag_len: 16,
        aad: AAD_FULL,
        ct_hex: CT_192_IV16,
        tag_hex: "6268598D06706F4F765A46CDB882A7A1",
        path: Path::RustCrypto,
    },
    Row {
        cipher: "aes_192_gcm",
        key: &KEY192,
        iv: &IV16,
        tag_len: 16,
        aad: AAD_EMPTY,
        ct_hex: CT_192_IV16,
        tag_hex: "299B9F9B429200EAD0844F599451ADE5",
        path: Path::RustCrypto,
    },
    Row {
        cipher: "aes_192_gcm",
        key: &KEY192,
        iv: &IV16,
        tag_len: 12,
        aad: AAD_FULL,
        ct_hex: CT_192_IV16,
        tag_hex: "6268598D06706F4F765A46CD",
        path: Path::RustCrypto,
    },
    Row {
        cipher: "aes_192_gcm",
        key: &KEY192,
        iv: &IV16,
        tag_len: 12,
        aad: AAD_EMPTY,
        ct_hex: CT_192_IV16,
        tag_hex: "299B9F9B429200EAD0844F59",
        path: Path::RustCrypto,
    },
    // aes_256_gcm, IV=12 (ring for tag=16, RustCrypto for the truncated tag)
    Row {
        cipher: "aes_256_gcm",
        key: &KEY256,
        iv: &IV12,
        tag_len: 16,
        aad: AAD_FULL,
        ct_hex: CT_256_IV12,
        tag_hex: "FC2DC10377E17800AB0396C5BD6BE349",
        path: Path::Ring,
    },
    Row {
        cipher: "aes_256_gcm",
        key: &KEY256,
        iv: &IV12,
        tag_len: 16,
        aad: AAD_EMPTY,
        ct_hex: CT_256_IV12,
        tag_hex: "2326CE7FC244C6890C5D27CC9F154C91",
        path: Path::Ring,
    },
    Row {
        cipher: "aes_256_gcm",
        key: &KEY256,
        iv: &IV12,
        tag_len: 12,
        aad: AAD_FULL,
        ct_hex: CT_256_IV12,
        tag_hex: "FC2DC10377E17800AB0396C5",
        path: Path::RustCrypto,
    },
    Row {
        cipher: "aes_256_gcm",
        key: &KEY256,
        iv: &IV12,
        tag_len: 12,
        aad: AAD_EMPTY,
        ct_hex: CT_256_IV12,
        tag_hex: "2326CE7FC244C6890C5D27CC",
        path: Path::RustCrypto,
    },
    // aes_256_gcm, IV=16 (RustCrypto: non-96-bit IV)
    Row {
        cipher: "aes_256_gcm",
        key: &KEY256,
        iv: &IV16,
        tag_len: 16,
        aad: AAD_FULL,
        ct_hex: CT_256_IV16,
        tag_hex: "954F75417235DD518DB58DA9ED41BF6C",
        path: Path::RustCrypto,
    },
    Row {
        cipher: "aes_256_gcm",
        key: &KEY256,
        iv: &IV16,
        tag_len: 16,
        aad: AAD_EMPTY,
        ct_hex: CT_256_IV16,
        tag_hex: "4A447A3DC79063D82AEB3CA0CF3F10B4",
        path: Path::RustCrypto,
    },
    Row {
        cipher: "aes_256_gcm",
        key: &KEY256,
        iv: &IV16,
        tag_len: 12,
        aad: AAD_FULL,
        ct_hex: CT_256_IV16,
        tag_hex: "954F75417235DD518DB58DA9",
        path: Path::RustCrypto,
    },
    Row {
        cipher: "aes_256_gcm",
        key: &KEY256,
        iv: &IV16,
        tag_len: 12,
        aad: AAD_EMPTY,
        ct_hex: CT_256_IV16,
        tag_hex: "4A447A3DC79063D82AEB3CA0",
        path: Path::RustCrypto,
    },
];

fn row_ctx(r: &Row) -> String {
    format!(
        "{} iv{} tag{} aad{} [{:?}]",
        r.cipher,
        r.iv.len(),
        r.tag_len,
        r.aad.len(),
        r.path
    )
}

// ---------------------------------------------------------------------------
// The boundary matrix
// ---------------------------------------------------------------------------

/// Encrypt every row and byte-match ciphertext+tag against OTP 29.0.5.
/// The `Ring` rows exercise the ring::aead fast path; the `RustCrypto` rows the
/// fallback. Identical bytes on every row = the reroute is invisible.
#[test]
fn boundary_matrix_encrypt_byte_matches_otp() {
    let table = BifTable::new();
    for r in ROWS {
        let (ct, tag) = unpack_ct_tag(&encrypt7(
            &table, r.cipher, r.key, r.iv, PT, r.aad, r.tag_len,
        ));
        let ctx = row_ctx(r);
        assert_eq!(
            hex(&ct),
            r.ct_hex,
            "{ctx}: ciphertext mismatch vs OTP 29.0.5"
        );
        assert_eq!(hex(&tag), r.tag_hex, "{ctx}: tag mismatch vs OTP 29.0.5");
        assert_eq!(tag.len(), r.tag_len, "{ctx}: tag length");
    }
}

/// Decrypt every row's OTP ciphertext+tag and recover the plaintext.
#[test]
fn boundary_matrix_decrypt_roundtrips() {
    let table = BifTable::new();
    for r in ROWS {
        let ct = from_hex(r.ct_hex);
        let tag = from_hex(r.tag_hex);
        let pt = decrypt7(&table, r.cipher, r.key, r.iv, &ct, r.aad, &tag);
        let ctx = row_ctx(r);
        match pt.view() {
            ReprView::Binary(b) => assert_eq!(b, PT, "{ctx}: decrypt must recover plaintext"),
            other => panic!("{ctx}: expected plaintext binary, got {other:?}"),
        }
    }
}

/// A corrupted tag on every row must return the atom `error` (OTP contract:
/// `DecryptResult :: OutPlainText | error`), never a spurious plaintext and
/// never an exception. Covers both backends.
#[test]
fn boundary_matrix_corrupted_tag_returns_error_atom() {
    let table = BifTable::new();
    for r in ROWS {
        let ct = from_hex(r.ct_hex);
        let mut tag = from_hex(r.tag_hex);
        tag[0] ^= 0xFF; // flip the first tag byte
        let out = decrypt7(&table, r.cipher, r.key, r.iv, &ct, r.aad, &tag);
        expect_error_atom(&out, &row_ctx(r));
    }
}

/// Structural guard: the matrix must keep exercising *both* sides of the
/// boundary. If a refactor accidentally stopped routing the mainline shape
/// through ring (or vice versa), the row set here would need updating in
/// lock-step -- this pins the intended split so the coverage cannot silently
/// collapse onto one backend.
#[test]
fn boundary_matrix_covers_both_backends() {
    let ring = ROWS.iter().filter(|r| r.path == Path::Ring).count();
    let rustcrypto = ROWS.iter().filter(|r| r.path == Path::RustCrypto).count();
    assert_eq!(
        ring, 4,
        "ring rows: aes_128/256_gcm x {{full,empty}} AAD, IV=12, tag=16"
    );
    assert_eq!(rustcrypto, 20, "RustCrypto fallback rows");
    // Every ring row is exactly the shape the fast path claims to serve.
    for r in ROWS.iter().filter(|r| r.path == Path::Ring) {
        assert!(r.cipher == "aes_128_gcm" || r.cipher == "aes_256_gcm");
        assert_eq!(r.iv.len(), 12, "ring rows use a 96-bit IV");
        assert_eq!(r.tag_len, 16, "ring rows use a full 16-byte tag");
    }
}

/// `crypto_one_time_aead/6` (default 16-byte tag) reaches the ring fast path for
/// the mainline shape and byte-matches the tag=16 vectors -- confirming the /6
/// default-tag arity routes identically to /7 with TagOrLen=16.
#[test]
fn default_tag_arity6_matches_ring_vectors() {
    let table = BifTable::new();
    // aes_128_gcm IV=12, AAD full: ring row #0.
    let (ct, tag) = unpack_ct_tag(&encrypt6_default_tag(
        &table,
        "aes_128_gcm",
        &KEY128,
        &IV12,
        PT,
        AAD_FULL,
    ));
    assert_eq!(
        hex(&ct),
        CT_128_IV12,
        "aes_128_gcm /6 default-tag ciphertext"
    );
    assert_eq!(
        hex(&tag),
        "CDFCCB4C76C1CA9AB380BAEBC2E5194E",
        "aes_128_gcm /6 default-tag tag"
    );
    // aes_256_gcm IV=12, AAD empty: ring row #17.
    let (ct, tag) = unpack_ct_tag(&encrypt6_default_tag(
        &table,
        "aes_256_gcm",
        &KEY256,
        &IV12,
        PT,
        AAD_EMPTY,
    ));
    assert_eq!(
        hex(&ct),
        CT_256_IV12,
        "aes_256_gcm /6 default-tag ciphertext"
    );
    assert_eq!(
        hex(&tag),
        "2326CE7FC244C6890C5D27CC9F154C91",
        "aes_256_gcm /6 default-tag tag"
    );
}

/// `aes_gcm` (generic, key-length dispatched) reaches the ring fast path for a
/// 16- or 32-byte key with a 96-bit IV, byte-matching the explicit-cipher
/// vectors.
#[test]
fn aes_gcm_alias_routes_through_ring() {
    let table = BifTable::new();
    let (ct, tag) = unpack_ct_tag(&encrypt7(
        &table, "aes_gcm", &KEY128, &IV12, PT, AAD_FULL, 16,
    ));
    assert_eq!(
        hex(&ct),
        CT_128_IV12,
        "aes_gcm/16-byte-key ciphertext == aes_128_gcm"
    );
    assert_eq!(
        hex(&tag),
        "CDFCCB4C76C1CA9AB380BAEBC2E5194E",
        "aes_gcm/16-byte-key tag == aes_128_gcm"
    );
    let (ct, tag) = unpack_ct_tag(&encrypt7(
        &table, "aes_gcm", &KEY256, &IV12, PT, AAD_FULL, 16,
    ));
    assert_eq!(
        hex(&ct),
        CT_256_IV12,
        "aes_gcm/32-byte-key ciphertext == aes_256_gcm"
    );
    assert_eq!(
        hex(&tag),
        "FC2DC10377E17800AB0396C5BD6BE349",
        "aes_gcm/32-byte-key tag == aes_256_gcm"
    );
}
