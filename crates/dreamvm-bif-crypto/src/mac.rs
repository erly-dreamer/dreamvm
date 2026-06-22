//! `crypto:mac/4` -- HMAC, CMAC, and Poly1305 authentication codes.
//!
//! ## OTP semantics
//!
//! ```erlang
//! crypto:mac(hmac, sha256, Key, Data) -> <<...32 bytes...>>
//! crypto:mac(cmac, aes_128_cbc, Key, Data) -> <<...16 bytes...>>
//! crypto:mac(poly1305, undefined, Key, Data) -> <<...16 bytes...>>
//! ```
//!
//! Three mac types are implemented:
//! - `hmac`: HMAC over any supported fixed-length hash algorithm.
//! - `cmac`: AES-CMAC per RFC 4493. SubType is the AES cipher variant
//!   (`aes_128_cbc`, `aes_192_cbc`, `aes_256_cbc`, `aes_cbc`).
//!   Key length selects the AES variant when `aes_cbc` is used.
//! - `poly1305`: Poly1305 MAC (RFC 8439). SubType must be `undefined`.
//!   Key must be 32 bytes.
//!
//! Raises `error:badarg` if Key or Data are not iodata, or if the SubType
//! is invalid for the given Type.
//! Raises `error:notsup` if Mac type is not recognised.
//!
//! OTP source: `lib/crypto/src/crypto.erl:mac/4`
//! C NIF:      `lib/crypto/c_src/mac.c:mac_nif`
//!
//! DREAM backends:
//! - hmac: `hmac` + RustCrypto digest crates (RFC 2104-identical to OpenSSL).
//! - cmac: `cmac` crate (RustCrypto AES-CMAC; RFC 4493-identical).
//! - poly1305: `poly1305` crate (RustCrypto; RFC 8439-identical).
//!
//! ## OTP citation for algorithm atoms
//!
//! `-type hmac_hash_algorithm() :: sha1() | sha2() | sha3() | sm3 | compatibility_only_hash().`
//! `lib/crypto/src/crypto.erl:1164`.
//! `-type cmac_cipher_algorithm() :: aes_128_cbc | aes_192_cbc | aes_256_cbc | aes_cbc | ...`
//! `lib/crypto/src/crypto.erl:1167`.

use aes::{Aes128, Aes192, Aes256};
use blake2::{Blake2b512, Blake2s256};
use cmac::{Cmac, Mac as CmacTrait};
use hmac::Hmac;
use md4::Md4;
use md5::Md5;
use poly1305::Poly1305;
use ripemd::Ripemd160;
use sha2::{Sha224, Sha256, Sha384, Sha512, Sha512_224, Sha512_256};
use sha3::{Sha3_224, Sha3_256, Sha3_384, Sha3_512};
use sm3::Sm3;

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};

use crate::hash::{atom_badarg, flatten_iodata};

/// `crypto:mac(Type, SubType, Key, Data) -> binary()`
///
/// Computes a MAC over `Data` with `Key`.
/// `Type` selects the MAC algorithm (`hmac`, `cmac`, `poly1305`).
/// `SubType` is the hash algorithm for hmac, cipher for cmac, or `undefined`
/// for poly1305.
///
/// OTP source: `lib/crypto/src/crypto.erl:mac/4`
/// C NIF:      `lib/crypto/c_src/mac.c:mac_nif`
///
/// Raises `error:badarg` if Key or Data are not iodata or SubType is invalid.
/// Raises `error:notsup` if mac_type is unknown.
#[dreamvm_bif_macro::bif(module = "crypto", name = "mac", arity = 4, cost = 50)]
pub fn bif_mac_4(
    mac_type: Term,
    hash_algo: Term,
    key: Term,
    data: Term,
) -> Result<Term, Exception> {
    let mac_type_str = match mac_type.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    match mac_type_str.as_str() {
        "hmac" => bif_mac_hmac(hash_algo, key, data),
        "cmac" => bif_mac_cmac(hash_algo, key, data),
        "poly1305" => bif_mac_poly1305(key, data),
        // Unknown mac type: badarg, matching OTP 29.0.1.
        // OTP: `crypto:mac(unknown_type, sha256, K, D)` raises
        // `error:{badarg,{"mac.c",251},"Unknown mac algorithm"}` (probed live).
        // OTP source: `lib/crypto/c_src/mac.c:251`, get_mac_type_no_fips() fail.
        _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
    }
}

/// HMAC dispatch (inner helper).
fn bif_mac_hmac(hash_algo: Term, key: Term, data: Term) -> Result<Term, Exception> {
    let key_bytes = flatten_iodata(&key)?;
    let key_bytes = key_bytes.as_slice();
    let data_bytes = flatten_iodata(&data)?;
    let data_bytes = data_bytes.as_slice();

    let mac_bytes: Vec<u8> = match hash_algo.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            // SHA-1 (canonical -- and only -- OTP atom: `sha`).
            // OTP: lib/crypto/c_src/mac.c, HMAC-SHA1 path.
            // The `hmac` crate requires a RustCrypto digest::Mac implementor.
            // ring does not implement that trait for its SHA-1; use ring::hmac
            // directly. HMAC-SHA1 bytes are algorithm-defined (RFC 2104) and
            // identical regardless of backend.
            "sha" => hmac_ring_sha1(key_bytes, data_bytes),
            // `sha1` is NOT an OTP HMAC hash type -- OTP raises error:badarg
            // "Bad digest algorithm for HMAC" (`lib/crypto/c_src/mac.c:281`;
            // probed live against OTP 29.0.1). Reject the former DREAM alias
            // with badarg (the unknown-atom fallback below raises notsup, which
            // would itself diverge from OTP).
            "sha1" => {
                return Err(Exception::error(Term::atom(atom_badarg().clone())));
            }
            "sha224" => {
                type HmacSha224 = Hmac<Sha224>;
                let mut mac = HmacSha224::new_from_slice(key_bytes)
                    .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
                mac.update(data_bytes);
                mac.finalize().into_bytes().to_vec()
            }
            "sha256" => {
                type HmacSha256 = Hmac<Sha256>;
                let mut mac = HmacSha256::new_from_slice(key_bytes)
                    .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
                mac.update(data_bytes);
                mac.finalize().into_bytes().to_vec()
            }
            "sha384" => {
                type HmacSha384 = Hmac<Sha384>;
                let mut mac = HmacSha384::new_from_slice(key_bytes)
                    .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
                mac.update(data_bytes);
                mac.finalize().into_bytes().to_vec()
            }
            "sha512" => {
                type HmacSha512 = Hmac<Sha512>;
                let mut mac = HmacSha512::new_from_slice(key_bytes)
                    .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
                mac.update(data_bytes);
                mac.finalize().into_bytes().to_vec()
            }
            "sha512_224" => {
                type HmacSha512_224 = Hmac<Sha512_224>;
                let mut mac = HmacSha512_224::new_from_slice(key_bytes)
                    .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
                mac.update(data_bytes);
                mac.finalize().into_bytes().to_vec()
            }
            "sha512_256" => {
                type HmacSha512_256 = Hmac<Sha512_256>;
                let mut mac = HmacSha512_256::new_from_slice(key_bytes)
                    .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
                mac.update(data_bytes);
                mac.finalize().into_bytes().to_vec()
            }
            "sha3_224" => {
                type HmacSha3_224 = Hmac<Sha3_224>;
                let mut mac = HmacSha3_224::new_from_slice(key_bytes)
                    .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
                mac.update(data_bytes);
                mac.finalize().into_bytes().to_vec()
            }
            "sha3_256" => {
                type HmacSha3_256 = Hmac<Sha3_256>;
                let mut mac = HmacSha3_256::new_from_slice(key_bytes)
                    .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
                mac.update(data_bytes);
                mac.finalize().into_bytes().to_vec()
            }
            "sha3_384" => {
                type HmacSha3_384 = Hmac<Sha3_384>;
                let mut mac = HmacSha3_384::new_from_slice(key_bytes)
                    .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
                mac.update(data_bytes);
                mac.finalize().into_bytes().to_vec()
            }
            "sha3_512" => {
                type HmacSha3_512 = Hmac<Sha3_512>;
                let mut mac = HmacSha3_512::new_from_slice(key_bytes)
                    .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
                mac.update(data_bytes);
                mac.finalize().into_bytes().to_vec()
            }
            "md5" => {
                type HmacMd5 = Hmac<Md5>;
                let mut mac = HmacMd5::new_from_slice(key_bytes)
                    .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
                mac.update(data_bytes);
                mac.finalize().into_bytes().to_vec()
            }
            "ripemd160" => {
                type HmacRipemd160 = Hmac<Ripemd160>;
                let mut mac = HmacRipemd160::new_from_slice(key_bytes)
                    .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
                mac.update(data_bytes);
                mac.finalize().into_bytes().to_vec()
            }
            "sm3" => {
                type HmacSm3 = Hmac<Sm3>;
                let mut mac = HmacSm3::new_from_slice(key_bytes)
                    .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
                mac.update(data_bytes);
                mac.finalize().into_bytes().to_vec()
            }
            // md4: OTP's compatibility_only_hash() includes md4 (deprecated,
            // RFC 1320). lib/crypto/src/crypto.erl:1164 hmac_hash_algorithm().
            "md4" => {
                type HmacMd4 = Hmac<Md4>;
                let mut mac = HmacMd4::new_from_slice(key_bytes)
                    .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
                mac.update(data_bytes);
                mac.finalize().into_bytes().to_vec()
            }
            // BLAKE2b-512 / BLAKE2s-256. OTP 22+ accepts blake2b/blake2s as
            // HMAC hash sub-types (probed live against OTP 29.0.1). DREAM
            // advertises both in crypto:supports(hashs), so they MUST work as
            // HMAC sub-types -- an earlier version raised notsup here, a
            // claimed-but-broken divergence (a `supports`-gated caller would
            // crash where OTP succeeds), now fixed. KAT-pinned in
            // tests/mac_oracle.rs.
            //
            // The `hmac` crate's `Hmac<D>` requires an EAGER-buffered digest
            // core; blake2's Blake2b512/Blake2s256 are LAZY-buffered
            // (variable-output cores), so `Hmac<Blake2*>` does not type-check.
            // OTP/OpenSSL compute HMAC-BLAKE2 as plain RFC 2104 over EVP_blake2*
            // with the digest's native block size (128 for blake2b, 64 for
            // blake2s), so apply RFC 2104 directly via `hmac_rfc2104`.
            "blake2b" => hmac_rfc2104::<Blake2b512>(key_bytes, data_bytes, 128),
            "blake2s" => hmac_rfc2104::<Blake2s256>(key_bytes, data_bytes, 64),
            // SHAKE128/256 are XOF algorithms and are not valid HMAC hash types.
            // OTP 29.0.1: `crypto:mac(hmac, shake128, K, D)` raises
            // `error:{error,{"mac.c",405},"Couldn't get mac"}` -- an OpenSSL
            // error propagated through the NIF. DREAM raises badarg (the
            // standard class for "invalid algorithm argument"), which is closer
            // to OTP's intent than notsup. The key invariant: NOT notsup.
            "shake128" | "shake256" => {
                return Err(Exception::error(Term::atom(atom_badarg().clone())));
            }
            // Unknown HMAC hash algorithm: badarg, matching OTP 29.0.1.
            // OTP: `crypto:mac(hmac, unknown_algo, K, D)` raises
            // `error:{badarg,{"mac.c",281},"Bad digest algorithm for HMAC"}`.
            // OTP source: `lib/crypto/c_src/mac.c:281`, get_mac_type_no_fips() fail.
            _ => {
                return Err(Exception::error(Term::atom(atom_badarg().clone())));
            }
        },
        _ => {
            return Err(Exception::error(Term::atom(atom_badarg().clone())));
        }
    };

    Ok(Term::binary(mac_bytes))
}

// ---------------------------------------------------------------------------
// SHA-1 HMAC via ring (ring provides SHA-1 but not through the digest trait)
// ---------------------------------------------------------------------------

/// Compute HMAC-SHA1 using `ring::hmac`.
///
/// The `hmac` crate requires a `digest::Mac + KeyInit` implementation.
/// `ring` does not implement the RustCrypto digest trait; it has its own
/// `ring::hmac` API. We use that for SHA-1 HMAC specifically.
///
/// OTP: HMAC-SHA1 is RFC 2104 / FIPS 198-1; bytes identical to OpenSSL's
///      HMAC-SHA1 regardless of SHA-1 backend.
fn hmac_ring_sha1(key: &[u8], data: &[u8]) -> Vec<u8> {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, key);
    ring::hmac::sign(&key, data).as_ref().to_vec()
}

// ---------------------------------------------------------------------------
// Generic RFC 2104 HMAC for digests the `hmac` crate cannot wrap directly
// ---------------------------------------------------------------------------

/// Compute HMAC per RFC 2104 over a fixed-output `Digest`, parameterised by the
/// digest's block size `B` in bytes.
///
/// The `hmac` crate's `Hmac<D>` only accepts eager-buffered cores, which
/// excludes blake2's variable-output cores (`Blake2b512` / `Blake2s256`). This
/// applies the textbook construction directly:
///
/// ```text
/// HMAC(K, m) = H((K' xor opad) || H((K' xor ipad) || m))
/// K' = H(K)        if len(K) > B
/// K' = K           otherwise   (zero-padded to B)
/// ```
///
/// with `ipad = 0x36 * B`, `opad = 0x5c * B`. For blake2b `B = 128`, for
/// blake2s `B = 64` (the EVP block sizes OpenSSL uses, which OTP's HMAC-BLAKE2
/// matches). Cross-checked byte-for-byte against OTP 29.0.1 in
/// `tests/mac_oracle.rs`.
fn hmac_rfc2104<D: digest::Digest>(key: &[u8], data: &[u8], block_size: usize) -> Vec<u8> {
    // Step 1: derive the block-sized key K'.
    let mut k = vec![0u8; block_size];
    if key.len() > block_size {
        let hashed = D::digest(key);
        k[..hashed.len()].copy_from_slice(&hashed);
    } else {
        k[..key.len()].copy_from_slice(key);
    }

    // Step 2: inner hash H((K' xor ipad) || data).
    let mut inner = D::new();
    let ipad: Vec<u8> = k.iter().map(|b| b ^ 0x36).collect();
    inner.update(&ipad);
    inner.update(data);
    let inner_digest = inner.finalize();

    // Step 3: outer hash H((K' xor opad) || inner_digest).
    let mut outer = D::new();
    let opad: Vec<u8> = k.iter().map(|b| b ^ 0x5c).collect();
    outer.update(&opad);
    outer.update(&inner_digest);
    outer.finalize().to_vec()
}

// ---------------------------------------------------------------------------
// CMAC dispatch
// ---------------------------------------------------------------------------

/// `crypto:mac(cmac, CipherAlgo, Key, Data) -> binary()`
///
/// AES-CMAC per RFC 4493. SubType selects the AES variant:
///   `aes_128_cbc`: AES-128 (16-byte key)
///   `aes_192_cbc`: AES-192 (24-byte key)
///   `aes_256_cbc`: AES-256 (32-byte key)
///   `aes_cbc`:     key length selects AES-128/192/256
///
/// OTP: lib/crypto/c_src/mac.c, EVP_MAC with "CMAC" provider.
/// All produce the RFC 4493-defined AES-CMAC bytes.
fn bif_mac_cmac(sub_type: Term, key: Term, data: Term) -> Result<Term, Exception> {
    let key_bytes = flatten_iodata(&key)?;
    let data_bytes = flatten_iodata(&data)?;

    let sub_str = match sub_type.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    // Dispatch on explicit cipher name, or on key length for `aes_cbc`.
    let mac_bytes: Vec<u8> = match sub_str.as_str() {
        "aes_128_cbc" => {
            if key_bytes.len() != 16 {
                return Err(Exception::error(Term::atom(atom_badarg().clone())));
            }
            cmac_aes128(&key_bytes, &data_bytes)?
        }
        "aes_192_cbc" => {
            if key_bytes.len() != 24 {
                return Err(Exception::error(Term::atom(atom_badarg().clone())));
            }
            cmac_aes192(&key_bytes, &data_bytes)?
        }
        "aes_256_cbc" => {
            if key_bytes.len() != 32 {
                return Err(Exception::error(Term::atom(atom_badarg().clone())));
            }
            cmac_aes256(&key_bytes, &data_bytes)?
        }
        "aes_cbc" => {
            // Key length selects the AES variant.
            match key_bytes.len() {
                16 => cmac_aes128(&key_bytes, &data_bytes)?,
                24 => cmac_aes192(&key_bytes, &data_bytes)?,
                32 => cmac_aes256(&key_bytes, &data_bytes)?,
                _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
            }
        }
        // Unknown CMAC cipher sub-type: badarg, matching OTP 29.0.1.
        // OTP: `crypto:mac(cmac, sha256, K, D)` raises
        // `error:{badarg,{"mac.c",331},"Unknown cipher"}` (probed live).
        // DREAM raises the bare atom `badarg` (the common OTP error convention);
        // the full 3-tuple reason shape is OTP-internal and not pattern-matched
        // by standard pure-BEAM error handling.
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    Ok(Term::binary(mac_bytes))
}

fn cmac_aes128(key: &[u8], data: &[u8]) -> Result<Vec<u8>, Exception> {
    let mut mac = <Cmac<Aes128> as CmacTrait>::new_from_slice(key)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    CmacTrait::update(&mut mac, data);
    Ok(mac.finalize().into_bytes().to_vec())
}

fn cmac_aes192(key: &[u8], data: &[u8]) -> Result<Vec<u8>, Exception> {
    let mut mac = <Cmac<Aes192> as CmacTrait>::new_from_slice(key)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    CmacTrait::update(&mut mac, data);
    Ok(mac.finalize().into_bytes().to_vec())
}

fn cmac_aes256(key: &[u8], data: &[u8]) -> Result<Vec<u8>, Exception> {
    let mut mac = <Cmac<Aes256> as CmacTrait>::new_from_slice(key)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    CmacTrait::update(&mut mac, data);
    Ok(mac.finalize().into_bytes().to_vec())
}

// ---------------------------------------------------------------------------
// Poly1305 dispatch
// ---------------------------------------------------------------------------

/// `crypto:mac(poly1305, undefined, Key, Data) -> binary()`
///
/// Poly1305 MAC per RFC 8439. Key must be 32 bytes. SubType (`hash_algo`
/// argument in mac/4) must be `undefined`.
///
/// OTP: lib/crypto/c_src/mac.c, EVP_MAC with "POLY1305" provider.
/// Bytes are RFC 8439-defined and identical to OpenSSL's Poly1305.
fn bif_mac_poly1305(key: Term, data: Term) -> Result<Term, Exception> {
    use poly1305::universal_hash::KeyInit;

    let key_bytes = flatten_iodata(&key)?;
    let data_bytes = flatten_iodata(&data)?;

    if key_bytes.len() != 32 {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }

    let key_arr: &[u8; 32] = key_bytes.as_slice().try_into().unwrap();
    let mac = Poly1305::new(key_arr.into());
    // RFC 8439 Poly1305 marks every message block with a `1` bit *above* the
    // block bytes: a full 16-byte block is processed as the 17-byte number
    // `2^128 + block`, and a final partial block of `n` bytes as `2^(8n) +
    // block`. That length-marking `1` bit is what `compute_unpadded` appends.
    // OTP's `crypto:mac(poly1305, ...)` (EVP_MAC "POLY1305") implements exactly
    // this.
    //
    // `UniversalHash::update_padded` only ZERO-pads the trailing partial block
    // to 16 bytes -- it omits the `1` marker after the message bytes -- so it
    // agrees with RFC 8439 only when the input length is a multiple of 16 and
    // produces a WRONG MAC for any message with a partial final block (any
    // non-block-aligned length). Use `compute_unpadded`, the standard
    // standalone-Poly1305 path. The ChaCha20-Poly1305 AEAD path is unaffected:
    // it runs through the `chacha20poly1305` crate, not this code.
    let result = mac.compute_unpadded(&data_bytes);
    Ok(Term::binary(result.as_slice().to_vec()))
}
