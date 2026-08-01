//! `crypto:cipher_info/1` and `crypto:hash_info/1`: algorithm metadata maps.
//!
//! Both BIFs return a map with fixed keys describing the algorithm's parameters.
//! Byte-exact against OTP 29.0.1 (verified with `crypto:cipher_info(aes_128_cbc)`
//! and `crypto:hash_info(sha256)` via escript).
//!
//! ## `cipher_info/1`
//!
//! Returns `#{type, mode, prop_aead, key_length, iv_length, block_size}`.
//!
//! The `type` field is the OpenSSL EVP_CIPHER NID (integer or `undefined`
//! for ciphers like AES-CTR and ChaCha20 that do not have a stable OpenSSL
//! NID in OTP's table). DREAM matches OTP's exact values.
//!
//! The `mode` field is one of: `cbc_mode`, `ctr_mode`, `ecb_mode`, `cfb_mode`,
//! `ofb_mode`, `gcm_mode`, `ccm_mode`, `stream_cipher`.
//!
//! OTP source: `lib/crypto/c_src/api_ng.c:cipher_info_nif` + `cipher_types.h`.
//!
//! ## `hash_info/1`
//!
//! Returns `#{size, type, block_size}` (output byte count, OpenSSL NID,
//! input block byte size).
//!
//! OTP source: `lib/crypto/c_src/hash.c:hash_info_nif`.
//!
//! Raises `error:badarg` for unknown cipher/hash atoms.

use std::sync::OnceLock;

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

use crate::hash::atom_badarg;

// ---------------------------------------------------------------------------
// Helper: intern a static atom once
// ---------------------------------------------------------------------------

fn a(slot: &'static OnceLock<Atom>, s: &'static str) -> Term {
    Term::atom(
        slot.get_or_init(|| Atom::from_utf8(s.as_bytes()).expect("ascii atom"))
            .clone(),
    )
}

// ---------------------------------------------------------------------------
// Build a Rust map term from a slice of (key, value) pairs.
//
// `dreamvm_term::Term` does not expose a public HashMap-backed map constructor
// directly in the library API; we use `Term::map` which accepts a flat
// `Vec<(Term, Term)>`.
// ---------------------------------------------------------------------------

fn make_map(pairs: Vec<(Term, Term)>) -> Term {
    Term::map_from_pairs(pairs)
}

// ---------------------------------------------------------------------------
// cipher_info table
// ---------------------------------------------------------------------------

/// OTP cipher_info table entry.
struct CipherInfoEntry {
    /// OpenSSL EVP NID, or `undefined` if not exposed by OTP.
    nid: Option<i64>,
    /// Mode atom string.
    mode: &'static str,
    /// Whether this is an AEAD cipher.
    prop_aead: bool,
    key_length: u32,
    iv_length: u32,
    block_size: u32,
}

impl CipherInfoEntry {
    const fn new(
        nid: Option<i64>,
        mode: &'static str,
        prop_aead: bool,
        key_length: u32,
        iv_length: u32,
        block_size: u32,
    ) -> Self {
        Self {
            nid,
            mode,
            prop_aead,
            key_length,
            iv_length,
            block_size,
        }
    }
}

fn lookup_cipher_info(name: &str) -> Option<CipherInfoEntry> {
    // Data captured from OTP 29.0.1 via escript:
    // `crypto:cipher_info(Cipher)` for each atom.
    // NID values are the OpenSSL EVP_CIPHER type integers; `undefined` for
    // ciphers OTP reports as `type => undefined`.
    // mode atoms: cbc_mode, ctr_mode, ecb_mode, cfb_mode, ofb_mode,
    //             gcm_mode, ccm_mode, stream_cipher.
    match name {
        // ----------------------------------------------------------------
        // AES-CBC
        // ----------------------------------------------------------------
        "aes_128_cbc" | "aes_cbc" => Some(CipherInfoEntry::new(
            Some(419),
            "cbc_mode",
            false,
            16,
            16,
            16,
        )),
        "aes_192_cbc" => Some(CipherInfoEntry::new(
            Some(423),
            "cbc_mode",
            false,
            24,
            16,
            16,
        )),
        "aes_256_cbc" => Some(CipherInfoEntry::new(
            Some(427),
            "cbc_mode",
            false,
            32,
            16,
            16,
        )),
        // ----------------------------------------------------------------
        // AES-CTR  (OTP reports type => undefined for CTR)
        // ----------------------------------------------------------------
        "aes_128_ctr" | "aes_ctr" => Some(CipherInfoEntry::new(None, "ctr_mode", false, 16, 16, 1)),
        "aes_192_ctr" => Some(CipherInfoEntry::new(None, "ctr_mode", false, 24, 16, 1)),
        "aes_256_ctr" => Some(CipherInfoEntry::new(None, "ctr_mode", false, 32, 16, 1)),
        // ----------------------------------------------------------------
        // AES-ECB
        // ----------------------------------------------------------------
        "aes_128_ecb" | "aes_ecb" => Some(CipherInfoEntry::new(
            Some(418),
            "ecb_mode",
            false,
            16,
            0,
            16,
        )),
        "aes_192_ecb" => Some(CipherInfoEntry::new(
            Some(422),
            "ecb_mode",
            false,
            24,
            0,
            16,
        )),
        "aes_256_ecb" => Some(CipherInfoEntry::new(
            Some(426),
            "ecb_mode",
            false,
            32,
            0,
            16,
        )),
        // ----------------------------------------------------------------
        // AES-CFB8
        // ----------------------------------------------------------------
        "aes_128_cfb8" => Some(CipherInfoEntry::new(
            Some(421),
            "cfb_mode",
            false,
            16,
            16,
            1,
        )),
        "aes_192_cfb8" => Some(CipherInfoEntry::new(
            Some(425),
            "cfb_mode",
            false,
            24,
            16,
            1,
        )),
        "aes_256_cfb8" => Some(CipherInfoEntry::new(
            Some(429),
            "cfb_mode",
            false,
            32,
            16,
            1,
        )),
        // ----------------------------------------------------------------
        // AES-CFB128
        // ----------------------------------------------------------------
        "aes_128_cfb128" | "aes_cfb128" => Some(CipherInfoEntry::new(
            Some(421),
            "cfb_mode",
            false,
            16,
            16,
            1,
        )),
        "aes_192_cfb128" => Some(CipherInfoEntry::new(
            Some(425),
            "cfb_mode",
            false,
            24,
            16,
            1,
        )),
        "aes_256_cfb128" => Some(CipherInfoEntry::new(
            Some(429),
            "cfb_mode",
            false,
            32,
            16,
            1,
        )),
        // ----------------------------------------------------------------
        // AES-OFB
        // ----------------------------------------------------------------
        "aes_128_ofb" => Some(CipherInfoEntry::new(
            Some(420),
            "ofb_mode",
            false,
            16,
            16,
            1,
        )),
        "aes_192_ofb" => Some(CipherInfoEntry::new(
            Some(424),
            "ofb_mode",
            false,
            24,
            16,
            1,
        )),
        "aes_256_ofb" => Some(CipherInfoEntry::new(
            Some(428),
            "ofb_mode",
            false,
            32,
            16,
            1,
        )),
        // ----------------------------------------------------------------
        // AES-GCM (prop_aead=true, iv_length=12, block_size=1)
        // ----------------------------------------------------------------
        "aes_128_gcm" | "aes_gcm" => {
            Some(CipherInfoEntry::new(Some(895), "gcm_mode", true, 16, 12, 1))
        }
        "aes_192_gcm" => Some(CipherInfoEntry::new(Some(898), "gcm_mode", true, 24, 12, 1)),
        "aes_256_gcm" => Some(CipherInfoEntry::new(Some(901), "gcm_mode", true, 32, 12, 1)),
        // ----------------------------------------------------------------
        // AES-CCM (prop_aead=true, iv_length=12, block_size=1)
        // ----------------------------------------------------------------
        "aes_128_ccm" | "aes_ccm" => {
            Some(CipherInfoEntry::new(Some(896), "ccm_mode", true, 16, 12, 1))
        }
        "aes_192_ccm" => Some(CipherInfoEntry::new(Some(899), "ccm_mode", true, 24, 12, 1)),
        "aes_256_ccm" => Some(CipherInfoEntry::new(Some(902), "ccm_mode", true, 32, 12, 1)),
        // ----------------------------------------------------------------
        // SM4 AEAD (provider ciphers have no legacy OpenSSL NID)
        // ----------------------------------------------------------------
        "sm4_gcm" => Some(CipherInfoEntry::new(None, "gcm_mode", true, 16, 12, 1)),
        "sm4_ccm" => Some(CipherInfoEntry::new(None, "ccm_mode", true, 16, 12, 1)),
        // ----------------------------------------------------------------
        // ChaCha20 (standalone, OTP type => undefined, stream_cipher)
        // ----------------------------------------------------------------
        "chacha20" => Some(CipherInfoEntry::new(
            None,
            "stream_cipher",
            false,
            32,
            16,
            1,
        )),
        // ----------------------------------------------------------------
        // ChaCha20-Poly1305 (AEAD, OTP type => undefined)
        // ----------------------------------------------------------------
        "chacha20_poly1305" => Some(CipherInfoEntry::new(None, "stream_cipher", true, 32, 12, 1)),
        // ----------------------------------------------------------------
        // 3-key Triple-DES CBC
        // ----------------------------------------------------------------
        "des_ede3_cbc" => Some(CipherInfoEntry::new(Some(44), "cbc_mode", false, 24, 8, 8)),
        _ => None,
    }
}

/// `crypto:cipher_info(Cipher) -> #{type, mode, prop_aead, key_length, iv_length, block_size}`
///
/// OTP source: `lib/crypto/c_src/api_ng.c:cipher_info_nif`.
///
/// # Errors
///
/// Raises `error:badarg` for unknown cipher atoms or non-atom input.
#[dreamvm_bif_macro::bif(module = "crypto", name = "cipher_info", arity = 1, cost = 2)]
pub fn bif_cipher_info_1(cipher: Term) -> Result<Term, Exception> {
    let name = match cipher.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let info = lookup_cipher_info(&name)
        .ok_or_else(|| Exception::error(Term::atom(atom_badarg().clone())))?;

    // Static atom slots for map keys.
    static K_TYPE: OnceLock<Atom> = OnceLock::new();
    static K_MODE: OnceLock<Atom> = OnceLock::new();
    static K_PROP_AEAD: OnceLock<Atom> = OnceLock::new();
    static K_KEY_LENGTH: OnceLock<Atom> = OnceLock::new();
    static K_IV_LENGTH: OnceLock<Atom> = OnceLock::new();
    static K_BLOCK_SIZE: OnceLock<Atom> = OnceLock::new();
    static A_UNDEFINED: OnceLock<Atom> = OnceLock::new();
    static A_TRUE: OnceLock<Atom> = OnceLock::new();
    static A_FALSE: OnceLock<Atom> = OnceLock::new();
    // Mode atoms
    static M_CBC: OnceLock<Atom> = OnceLock::new();
    static M_CTR: OnceLock<Atom> = OnceLock::new();
    static M_ECB: OnceLock<Atom> = OnceLock::new();
    static M_CFB: OnceLock<Atom> = OnceLock::new();
    static M_OFB: OnceLock<Atom> = OnceLock::new();
    static M_GCM: OnceLock<Atom> = OnceLock::new();
    static M_CCM: OnceLock<Atom> = OnceLock::new();
    static M_STREAM: OnceLock<Atom> = OnceLock::new();

    let mode_term = match info.mode {
        "cbc_mode" => a(&M_CBC, "cbc_mode"),
        "ctr_mode" => a(&M_CTR, "ctr_mode"),
        "ecb_mode" => a(&M_ECB, "ecb_mode"),
        "cfb_mode" => a(&M_CFB, "cfb_mode"),
        "ofb_mode" => a(&M_OFB, "ofb_mode"),
        "gcm_mode" => a(&M_GCM, "gcm_mode"),
        "ccm_mode" => a(&M_CCM, "ccm_mode"),
        "stream_cipher" => a(&M_STREAM, "stream_cipher"),
        _ => unreachable!("unknown mode string in cipher info table"),
    };

    let type_term = match info.nid {
        Some(n) => Term::int(n),
        None => a(&A_UNDEFINED, "undefined"),
    };

    let aead_term = if info.prop_aead {
        a(&A_TRUE, "true")
    } else {
        a(&A_FALSE, "false")
    };

    let pairs = vec![
        (a(&K_TYPE, "type"), type_term),
        (a(&K_MODE, "mode"), mode_term),
        (a(&K_PROP_AEAD, "prop_aead"), aead_term),
        (
            a(&K_KEY_LENGTH, "key_length"),
            Term::int(info.key_length as i64),
        ),
        (
            a(&K_IV_LENGTH, "iv_length"),
            Term::int(info.iv_length as i64),
        ),
        (
            a(&K_BLOCK_SIZE, "block_size"),
            Term::int(info.block_size as i64),
        ),
    ];
    Ok(make_map(pairs))
}

// ---------------------------------------------------------------------------
// hash_info table
// ---------------------------------------------------------------------------

struct HashInfoEntry {
    /// Output digest size in bytes.
    size: u32,
    /// OpenSSL EVP_MD NID (integer or `undefined`).
    nid: Option<i64>,
    /// Input block size in bytes.
    block_size: u32,
}

impl HashInfoEntry {
    const fn new(size: u32, nid: Option<i64>, block_size: u32) -> Self {
        Self {
            size,
            nid,
            block_size,
        }
    }
}

fn lookup_hash_info(name: &str) -> Option<HashInfoEntry> {
    // Data captured from OTP 29.0.1 via `crypto:hash_info(Algo)`.
    // NID `type` field: the OpenSSL EVP_MD NID.
    // For SHA-1: OTP returns `#{size => 20, type => 64, block_size => 64}`.
    // Note: sha512_224 / sha512_256 output sizes are 28 and 32 bytes.
    match name {
        "sha" => Some(HashInfoEntry::new(20, Some(64), 64)),
        "sha224" => Some(HashInfoEntry::new(28, Some(675), 64)),
        "sha256" => Some(HashInfoEntry::new(32, Some(672), 64)),
        "sha384" => Some(HashInfoEntry::new(48, Some(673), 128)),
        "sha512" => Some(HashInfoEntry::new(64, Some(674), 128)),
        "sha3_224" => Some(HashInfoEntry::new(28, Some(1096), 144)),
        "sha3_256" => Some(HashInfoEntry::new(32, Some(1097), 136)),
        "sha3_384" => Some(HashInfoEntry::new(48, Some(1098), 104)),
        "sha3_512" => Some(HashInfoEntry::new(64, Some(1099), 72)),
        "md5" => Some(HashInfoEntry::new(16, Some(4), 64)),
        "md4" => Some(HashInfoEntry::new(16, Some(5), 64)),
        "ripemd160" => Some(HashInfoEntry::new(20, Some(117), 64)),
        "sm3" => Some(HashInfoEntry::new(32, Some(1249), 64)),
        _ => None,
    }
}

/// `crypto:hash_info(Hash) -> #{size, type, block_size}`
///
/// OTP source: `lib/crypto/c_src/hash.c:hash_info_nif`.
///
/// # Errors
///
/// Raises `error:badarg` for unknown hash atoms or non-atom input.
#[dreamvm_bif_macro::bif(module = "crypto", name = "hash_info", arity = 1, cost = 2)]
pub fn bif_hash_info_1(hash: Term) -> Result<Term, Exception> {
    let name = match hash.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let info = lookup_hash_info(&name)
        .ok_or_else(|| Exception::error(Term::atom(atom_badarg().clone())))?;

    static K_SIZE: OnceLock<Atom> = OnceLock::new();
    static K_TYPE: OnceLock<Atom> = OnceLock::new();
    static K_BLOCK_SIZE: OnceLock<Atom> = OnceLock::new();
    static A_UNDEFINED: OnceLock<Atom> = OnceLock::new();

    let type_term = match info.nid {
        Some(n) => Term::int(n),
        None => a(&A_UNDEFINED, "undefined"),
    };

    let pairs = vec![
        (a(&K_SIZE, "size"), Term::int(info.size as i64)),
        (a(&K_TYPE, "type"), type_term),
        (
            a(&K_BLOCK_SIZE, "block_size"),
            Term::int(info.block_size as i64),
        ),
    ];
    Ok(make_map(pairs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::ReprView;

    fn map_lookup(map: &Term, key: &str) -> Option<Term> {
        match map.view() {
            ReprView::Map(sm) => {
                for (k, v) in sm.as_slice() {
                    if matches!(k.view(), ReprView::Atom(a) if a.atom().as_str() == key) {
                        return Some(v.clone());
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn assert_int(t: &Term, expected: i64, label: &str) {
        match t.view() {
            ReprView::Int(n) => assert_eq!(n, expected, "{label}"),
            other => panic!("{label}: expected Int({expected}), got {other:?}"),
        }
    }

    fn assert_atom(t: &Term, expected: &str, label: &str) {
        match t.view() {
            ReprView::Atom(a) => assert_eq!(a.atom().as_str(), expected, "{label}"),
            other => panic!("{label}: expected Atom({expected:?}), got {other:?}"),
        }
    }

    #[test]
    fn cipher_info_aes_128_cbc_matches_otp() {
        let out = bif_cipher_info_1_inner(Term::atom(
            erly_symbols::Atom::from_utf8(b"aes_128_cbc").unwrap(),
        ))
        .expect("cipher_info(aes_128_cbc)");
        assert_int(&map_lookup(&out, "type").unwrap(), 419, "type");
        assert_atom(&map_lookup(&out, "mode").unwrap(), "cbc_mode", "mode");
        assert_atom(
            &map_lookup(&out, "prop_aead").unwrap(),
            "false",
            "prop_aead",
        );
        assert_int(&map_lookup(&out, "key_length").unwrap(), 16, "key_length");
        assert_int(&map_lookup(&out, "iv_length").unwrap(), 16, "iv_length");
        assert_int(&map_lookup(&out, "block_size").unwrap(), 16, "block_size");
    }

    #[test]
    fn cipher_info_aes_128_gcm_matches_otp() {
        let out = bif_cipher_info_1_inner(Term::atom(
            erly_symbols::Atom::from_utf8(b"aes_128_gcm").unwrap(),
        ))
        .expect("cipher_info(aes_128_gcm)");
        assert_int(&map_lookup(&out, "type").unwrap(), 895, "type");
        assert_atom(&map_lookup(&out, "mode").unwrap(), "gcm_mode", "mode");
        assert_atom(&map_lookup(&out, "prop_aead").unwrap(), "true", "prop_aead");
        assert_int(&map_lookup(&out, "key_length").unwrap(), 16, "key_length");
        assert_int(&map_lookup(&out, "iv_length").unwrap(), 12, "iv_length");
        assert_int(&map_lookup(&out, "block_size").unwrap(), 1, "block_size");
    }

    #[test]
    fn cipher_info_chacha20_poly1305_matches_otp() {
        let out = bif_cipher_info_1_inner(Term::atom(
            erly_symbols::Atom::from_utf8(b"chacha20_poly1305").unwrap(),
        ))
        .expect("cipher_info(chacha20_poly1305)");
        // OTP 29.0.1: type => undefined, mode => stream_cipher, prop_aead => true
        assert_atom(&map_lookup(&out, "type").unwrap(), "undefined", "type");
        assert_atom(&map_lookup(&out, "mode").unwrap(), "stream_cipher", "mode");
        assert_atom(&map_lookup(&out, "prop_aead").unwrap(), "true", "prop_aead");
        assert_int(&map_lookup(&out, "key_length").unwrap(), 32, "key_length");
        assert_int(&map_lookup(&out, "iv_length").unwrap(), 12, "iv_length");
        assert_int(&map_lookup(&out, "block_size").unwrap(), 1, "block_size");
    }

    #[test]
    fn cipher_info_aes_128_ccm_matches_otp() {
        let out = bif_cipher_info_1_inner(Term::atom(
            erly_symbols::Atom::from_utf8(b"aes_128_ccm").unwrap(),
        ))
        .expect("cipher_info(aes_128_ccm)");
        assert_int(&map_lookup(&out, "type").unwrap(), 896, "type");
        assert_atom(&map_lookup(&out, "mode").unwrap(), "ccm_mode", "mode");
        assert_atom(&map_lookup(&out, "prop_aead").unwrap(), "true", "prop_aead");
        assert_int(&map_lookup(&out, "key_length").unwrap(), 16, "key_length");
        assert_int(&map_lookup(&out, "iv_length").unwrap(), 12, "iv_length");
    }

    #[test]
    fn cipher_info_des_ede3_cbc_matches_otp() {
        let out = bif_cipher_info_1_inner(Term::atom(
            erly_symbols::Atom::from_utf8(b"des_ede3_cbc").unwrap(),
        ))
        .expect("cipher_info(des_ede3_cbc)");
        assert_int(&map_lookup(&out, "type").unwrap(), 44, "type");
        assert_int(&map_lookup(&out, "key_length").unwrap(), 24, "key_length");
        assert_int(&map_lookup(&out, "iv_length").unwrap(), 8, "iv_length");
        assert_int(&map_lookup(&out, "block_size").unwrap(), 8, "block_size");
    }

    #[test]
    fn cipher_info_unknown_is_badarg() {
        let err =
            bif_cipher_info_1_inner(Term::atom(erly_symbols::Atom::from_utf8(b"rot13").unwrap()))
                .expect_err("unknown cipher must raise");
        assert!(
            matches!(err.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "expected badarg, got {:?}",
            err.value
        );
    }

    #[test]
    fn hash_info_sha256_matches_otp() {
        let out = bif_hash_info_1_inner(Term::atom(
            erly_symbols::Atom::from_utf8(b"sha256").unwrap(),
        ))
        .expect("hash_info(sha256)");
        assert_int(&map_lookup(&out, "size").unwrap(), 32, "size");
        assert_int(&map_lookup(&out, "type").unwrap(), 672, "type");
        assert_int(&map_lookup(&out, "block_size").unwrap(), 64, "block_size");
    }

    #[test]
    fn hash_info_sha512_matches_otp() {
        let out = bif_hash_info_1_inner(Term::atom(
            erly_symbols::Atom::from_utf8(b"sha512").unwrap(),
        ))
        .expect("hash_info(sha512)");
        assert_int(&map_lookup(&out, "size").unwrap(), 64, "size");
        assert_int(&map_lookup(&out, "type").unwrap(), 674, "type");
        assert_int(&map_lookup(&out, "block_size").unwrap(), 128, "block_size");
    }

    #[test]
    fn hash_info_unknown_is_badarg() {
        let err = bif_hash_info_1_inner(Term::atom(
            erly_symbols::Atom::from_utf8(b"sha9_ultra").unwrap(),
        ))
        .expect_err("unknown hash must raise");
        assert!(
            matches!(err.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "expected badarg, got {:?}",
            err.value
        );
    }
}
