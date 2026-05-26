//! `crypto:hash/2` -- one-shot hash over a binary.
//!
//! ## OTP semantics
//!
//! ```erlang
//! crypto:hash(sha256, <<"abc">>) -> <<...32 bytes...>>
//! crypto:hash(unknown_algo, <<"abc">>) -> {error, notsup}  % or exception
//! ```
//!
//! OTP raises `error:notsup` for unsupported algorithms (not `badarg`).
//! Source: `lib/crypto/src/crypto.erl:hash/2` calls `hash_nif/3`;
//! `lib/crypto/c_src/crypto.c:crypto_one_time_hash` returns the error tuple.
//!
//! ## Algorithm support
//!
//! | OTP atom    | Backend          | ring const / crate          |
//! |-------------|------------------|-----------------------------|
//! | `sha`       | `ring::digest`   | `digest::SHA1_FOR_LEGACY_USE_ONLY` |
//! | `sha256`    | `ring::digest`   | `digest::SHA256`            |
//! | `sha512`    | `ring::digest`   | `digest::SHA512`            |
//! | `sha1`      | `ring::digest`   | `digest::SHA1_FOR_LEGACY_USE_ONLY` (alias) |
//! | `md5`       | `md-5`           | `Md5::digest`               |
//! | `sha3_256`  | `tiny-keccak`    | `Sha3::v256()`              |
//! | `sha3_512`  | `tiny-keccak`    | `Sha3::v512()`              |
//! | `blake2b`   | deferred         | `notsup`                    |
//!
//! OTP atom for SHA-1 is `sha` (OTP `lib/crypto/src/crypto.erl:704`:
//! `-type sha1() :: sha.`). DREAM accepts both `sha` and `sha1`; both
//! map to the same digest. OTP callers use `sha`; `sha1` is accepted for
//! compatibility with code that was written against the OTP-internal alias.
//!
//! OTP citations:
//!   sha/sha1/sha256/sha512: `lib/crypto/c_src/hash.c` `engine_hash_nif`.
//!   sha3_256/sha3_512:  OTP 26+ wraps OpenSSL `EVP_sha3_256/EVP_sha3_512`.
//!   md5:                OTP `EVP_md5` (legacy; still required by TLS/HTTP).
//!   blake2b:            OTP `EVP_blake2b512`; deferred (v0.3+/v0.4 sweep).

use std::sync::OnceLock;

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};
use erly_symbols::Atom;
use md5::Md5;
use ring::digest;
use tiny_keccak::{Hasher as KeccakHasher, Sha3};

// ---------------------------------------------------------------------------
// Cached atoms
// ---------------------------------------------------------------------------

fn atom_notsup() -> &'static Atom {
    static ATOM: OnceLock<Atom> = OnceLock::new();
    ATOM.get_or_init(|| Atom::from_utf8(b"notsup").expect("notsup is valid ASCII"))
}

fn atom_badarg() -> &'static Atom {
    static ATOM: OnceLock<Atom> = OnceLock::new();
    ATOM.get_or_init(|| Atom::from_utf8(b"badarg").expect("badarg is valid ASCII"))
}

// ---------------------------------------------------------------------------
// Public BIF body
// ---------------------------------------------------------------------------

/// `crypto:hash(Algorithm, Binary) -> Binary`
///
/// OTP source: `lib/crypto/src/crypto.erl:hash/2`
/// C NIF:      `lib/crypto/c_src/crypto.c:crypto_one_time_hash`
///
/// Raises `error:badarg` if the second argument is not a binary.
/// Raises `error:notsup` if the algorithm atom is not supported.
pub(crate) fn bif_hash_2_inner(algo: Term, data: Term) -> Result<Term, Exception> {
    // Extract binary bytes -- badarg if not a binary.
    let bytes: &[u8] = match &data.0 {
        Repr::Binary(v) => v.as_slice(),
        _ => {
            let atom = atom_badarg().clone();
            return Err(Exception::error(Term::atom(atom)));
        }
    };

    // Dispatch on the algorithm atom.
    let digest_bytes: Vec<u8> = match &algo.0 {
        Repr::Atom(a) => match a.atom().as_str() {
            // ring-backed SHA family.
            // OTP: lib/crypto/c_src/hash.c, EVP_sha256 path.
            "sha256" => {
                let d = digest::digest(&digest::SHA256, bytes);
                d.as_ref().to_vec()
            }
            // OTP: lib/crypto/c_src/hash.c, EVP_sha512 path.
            "sha512" => {
                let d = digest::digest(&digest::SHA512, bytes);
                d.as_ref().to_vec()
            }
            // OTP atom for SHA-1 is `sha` (crypto.erl:704: `-type sha1() :: sha.`).
            // DREAM accepts `sha1` as an alias for compatibility with non-OTP callers.
            // Both map to the same digest bytes.
            // OTP: lib/crypto/c_src/hash.c, EVP_sha1 path.
            // ring uses a legacy label but the algorithm is standard SHA-1.
            "sha" | "sha1" => {
                let d = digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, bytes);
                d.as_ref().to_vec()
            }
            // md-5 crate: RustCrypto compatible, same bytes as OpenSSL MD5.
            // OTP: lib/crypto/c_src/hash.c, EVP_md5 path.
            "md5" => {
                use md5::Digest;
                let mut h = Md5::new();
                md5::Digest::update(&mut h, bytes);
                md5::Digest::finalize(h).to_vec()
            }
            // tiny-keccak SHA3-256: NIST FIPS 202 compliant.
            // OTP: lib/crypto/c_src/hash.c, EVP_sha3_256 path (OTP 26+).
            "sha3_256" => {
                let mut h = Sha3::v256();
                h.update(bytes);
                let mut out = [0u8; 32];
                h.finalize(&mut out);
                out.to_vec()
            }
            // tiny-keccak SHA3-512: NIST FIPS 202 compliant.
            // OTP: lib/crypto/c_src/hash.c, EVP_sha3_512 path (OTP 26+).
            "sha3_512" => {
                let mut h = Sha3::v512();
                h.update(bytes);
                let mut out = [0u8; 64];
                h.finalize(&mut out);
                out.to_vec()
            }
            // blake2b: deferred. The `blake2` RustCrypto crate exists but is not
            // yet in the workspace dependency set. Adding it in isolation (for a
            // single algorithm) would be premature; it belongs in the v0.3+/v0.4
            // algorithm sweep when broader Phoenix-needed crypto algorithms are
            // added together and the workspace dep footprint is reviewed as a unit.
            // OTP: lib/crypto/c_src/hash.c, EVP_blake2b512 path.
            "blake2b" => {
                let atom = atom_notsup().clone();
                return Err(Exception::error(Term::atom(atom)));
            }
            // Any other atom: not supported.
            _ => {
                let atom = atom_notsup().clone();
                return Err(Exception::error(Term::atom(atom)));
            }
        },
        _ => {
            // Algorithm is not an atom at all.
            let atom = atom_badarg().clone();
            return Err(Exception::error(Term::atom(atom)));
        }
    };

    Ok(Term(Repr::Binary(digest_bytes)))
}
