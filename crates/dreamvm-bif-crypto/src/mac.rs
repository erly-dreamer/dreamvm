//! `crypto:mac/4` -- HMAC authentication code.
//!
//! ## OTP semantics
//!
//! ```erlang
//! crypto:mac(hmac, sha256, Key, Data) -> <<...32 bytes...>>
//! ```
//!
//! Only `hmac` Mac type is implemented at v0.4. `cmac` and `poly1305` are
//! deferred (no current Phoenix-path consumer). Engineering reason: implement
//! what the acceptance test exercises; do not build more than needed.
//!
//! The Hash sub-type maps to the same algorithm atoms as `crypto:hash/2`
//! (sha, sha1, sha224, sha256, sha384, sha512, sha512_224, sha512_256,
//!  sha3_224, sha3_256, sha3_384, sha3_512, md5, ripemd160, sm3).
//! SHAKE algorithms are not valid HMAC hash types (XOF; OTP returns notsup).
//!
//! Raises `error:badarg` if Key or Data are not binaries.
//! Raises `error:notsup` if Mac type is not `hmac` or Hash atom is not
//! a supported fixed-length algorithm.
//!
//! OTP source: `lib/crypto/src/crypto.erl:mac/4`
//! C NIF:      `lib/crypto/c_src/mac.c:mac_nif`
//!             backed by `EVP_MAC_CTX` / `HMAC_CTX` (OpenSSL).
//!
//! DREAM uses the `hmac` + `digest` RustCrypto crates (same algorithm family).
//! The MAC bytes are identical to OpenSSL HMAC for all hash algorithms where
//! the underlying digest matches (FIPS 198-1 / RFC 2104 -- algorithm-independent).
//!
//! ## OTP citation for algorithm atoms
//!
//! `-type hmac_hash_algorithm() :: sha1() | sha2() | sha3() | sm3 | compatibility_only_hash().`
//! `lib/crypto/src/crypto.erl:1164`.

use hmac::{Hmac, Mac as HmacTrait};
use md5::Md5;
use ripemd::Ripemd160;
use sha2::{Sha224, Sha256, Sha384, Sha512, Sha512_224, Sha512_256};
use sha3::{Sha3_224, Sha3_256, Sha3_384, Sha3_512};
use sm3::Sm3;

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

use crate::hash::{atom_badarg, atom_notsup, flatten_iodata};

/// `crypto:mac(hmac, HashAlgo, Key, Data) -> binary()`
///
/// Computes an HMAC over `Data` with `Key` using `HashAlgo`.
///
/// OTP source: `lib/crypto/src/crypto.erl:mac/4`
/// C NIF:      `lib/crypto/c_src/mac.c:mac_nif`
///
/// Raises `error:badarg` if Key or Data are not binaries.
/// Raises `error:notsup` if mac_type is not `hmac` or hash_algo is unknown.
#[dreamvm_bif_macro::bif(module = "crypto", name = "mac", arity = 4, cost = 50)]
pub fn bif_mac_4(
    mac_type: Term,
    hash_algo: Term,
    key: Term,
    data: Term,
) -> Result<Term, Exception> {
    // Only `hmac` is supported at v0.4.
    match &mac_type.0 {
        Repr::Atom(a) if a.atom().as_str() == "hmac" => {}
        Repr::Atom(_) => {
            return Err(Exception::error(Term::atom(atom_notsup().clone())));
        }
        _ => {
            return Err(Exception::error(Term::atom(atom_badarg().clone())));
        }
    }

    let key_bytes = flatten_iodata(&key)?;
    let key_bytes = key_bytes.as_slice();
    let data_bytes = flatten_iodata(&data)?;
    let data_bytes = data_bytes.as_slice();

    let mac_bytes: Vec<u8> = match &hash_algo.0 {
        Repr::Atom(a) => match a.atom().as_str() {
            // SHA-1 (canonical OTP atom: `sha`; also accept `sha1`).
            // OTP: lib/crypto/c_src/mac.c, HMAC-SHA1 path.
            // The `hmac` crate requires a RustCrypto digest::Mac implementor.
            // ring does not implement that trait for its SHA-1; use ring::hmac
            // directly. HMAC-SHA1 bytes are algorithm-defined (RFC 2104) and
            // identical regardless of backend.
            "sha" | "sha1" => hmac_ring_sha1(key_bytes, data_bytes),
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
            // SHAKE128/256 are XOF algorithms and are not valid HMAC hash types.
            // OTP: `hmac_hash_algorithm()` does not include `sha3_xof()`.
            "shake128" | "shake256" => {
                return Err(Exception::error(Term::atom(atom_notsup().clone())));
            }
            _ => {
                return Err(Exception::error(Term::atom(atom_notsup().clone())));
            }
        },
        _ => {
            return Err(Exception::error(Term::atom(atom_badarg().clone())));
        }
    };

    Ok(Term(Repr::Binary(mac_bytes)))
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
