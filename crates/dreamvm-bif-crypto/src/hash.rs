//! `crypto:hash/2` and `crypto:hash_xof/3` -- one-shot hash over a binary.
//!
//! ## OTP semantics
//!
//! ```erlang
//! crypto:hash(sha256, <<"abc">>) -> <<...32 bytes...>>
//! crypto:hash_xof(shake128, <<"abc">>, 32) -> <<...32 bytes...>>
//! crypto:hash(unknown_algo, <<"abc">>) -> raises error:notsup
//! ```
//!
//! OTP raises `error:notsup` for unsupported algorithms (not `badarg`).
//! Source: `lib/crypto/src/crypto.erl:hash/2` calls `hash_nif/3`;
//!         `lib/crypto/c_src/hash.c:engine_hash_nif`.
//! XOF source: `lib/crypto/src/crypto.erl:hash_xof/3` calls `hash_xof_nif/4`;
//!             `lib/crypto/c_src/hash.c:hash_xof_nif`.
//!
//! SHAKE128/256 are "extendable output functions" (XOFs) -- they do not have a
//! fixed output length. In OTP they are accessible via `crypto:hash_xof/3`, not
//! `crypto:hash/2`. DREAM mirrors this distinction.
//!
//! ## Algorithm support
//!
//! | OTP atom       | Backend      | Notes                                      |
//! |----------------|--------------|--------------------------------------------|
//! | `sha`          | `ring`       | SHA-1; OTP canonical atom (crypto.erl:704) |
//! | `sha1`         | `ring`       | SHA-1 alias; DREAM extension               |
//! | `sha224`       | `sha2`       | SHA-2 family; ring exposes 256/512 only    |
//! | `sha256`       | `ring`       | SHA-2 family                               |
//! | `sha384`       | `sha2`       | SHA-2 family                               |
//! | `sha512`       | `ring`       | SHA-2 family                               |
//! | `sha512_224`   | `sha2`       | SHA-512/224 truncation; OTP 24+            |
//! | `sha512_256`   | `sha2`       | SHA-512/256 truncation; OTP 24+            |
//! | `sha3_224`     | `sha3`       | NIST FIPS 202                              |
//! | `sha3_256`     | `sha3`       | NIST FIPS 202 (was tiny-keccak at v0.3)    |
//! | `sha3_384`     | `sha3`       | NIST FIPS 202                              |
//! | `sha3_512`     | `sha3`       | NIST FIPS 202 (was tiny-keccak at v0.3)    |
//! | `ripemd160`    | `ripemd`     | OTP: lib/crypto/c_src/hash.c EVP_ripemd160 |
//! | `sm3`          | `sm3`        | GM/T 0004-2012; OTP 25+                    |
//! | `md5`          | `md-5`       | OTP: EVP_md5 (legacy; still TLS-required)  |
//! | `shake128`     | `sha3`       | XOF; hash_xof/3 only                       |
//! | `shake256`     | `sha3`       | XOF; hash_xof/3 only                       |
//!
//! OTP citations:
//!   sha/sha1/sha256/sha512: `lib/crypto/c_src/hash.c` `engine_hash_nif`.
//!   sha224/sha384/sha512_224/sha512_256: same file, EVP_sha224/EVP_sha384/
//!     EVP_sha512_224/EVP_sha512_256 paths. OTP 24+.
//!   sha3_*: OTP 26+, EVP_sha3_224/256/384/512.
//!   shake128/shake256: OTP 26+, `hash_xof_nif`, variable-length XOF output.
//!   ripemd160: EVP_ripemd160 path.
//!   sm3: EVP_sm3 path; added OTP 25 (commit tagged OTP-25.0).
//!   md5: EVP_md5 (legacy; still required by TLS/HTTP).

use std::sync::OnceLock;

use digest::Digest;
use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};
use erly_symbols::Atom;
use md5::Md5;
use ring::digest as ring_digest;
use ripemd::Ripemd160;
use sha2::{Sha224, Sha384, Sha512_224, Sha512_256};
use sha3::{Sha3_224, Sha3_256, Sha3_384, Sha3_512, Shake128, Shake256};
use sm3::Sm3;

// ---------------------------------------------------------------------------
// Cached atoms
// ---------------------------------------------------------------------------

pub(crate) fn atom_notsup() -> &'static Atom {
    static ATOM: OnceLock<Atom> = OnceLock::new();
    ATOM.get_or_init(|| Atom::from_utf8(b"notsup").expect("notsup is valid ASCII"))
}

pub(crate) fn atom_badarg() -> &'static Atom {
    static ATOM: OnceLock<Atom> = OnceLock::new();
    ATOM.get_or_init(|| Atom::from_utf8(b"badarg").expect("badarg is valid ASCII"))
}

// ---------------------------------------------------------------------------
// Helper: extract binary bytes from a Term or raise badarg
// ---------------------------------------------------------------------------

pub(crate) fn extract_binary(term: &Term) -> Result<&[u8], Exception> {
    match &term.0 {
        Repr::Binary(v) => Ok(v.as_slice()),
        _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
    }
}

// ---------------------------------------------------------------------------
// Public BIF body: crypto:hash/2
// ---------------------------------------------------------------------------

/// `crypto:hash(Algorithm, Binary) -> Binary`
///
/// OTP source: `lib/crypto/src/crypto.erl:hash/2`
/// C NIF:      `lib/crypto/c_src/hash.c:engine_hash_nif`
///
/// Raises `error:badarg` if the second argument is not a binary.
/// Raises `error:notsup` if the algorithm atom is not a fixed-length algorithm.
/// Note: SHAKE128/SHAKE256 are XOF algorithms -- they raise `error:notsup` here
///       and are only accessible via `crypto:hash_xof/3`.
pub(crate) fn bif_hash_2_inner(algo: Term, data: Term) -> Result<Term, Exception> {
    let bytes = extract_binary(&data)?;

    let digest_bytes: Vec<u8> = match &algo.0 {
        Repr::Atom(a) => match a.atom().as_str() {
            // ring-backed SHA-1 (canonical OTP atom: `sha`).
            // OTP: lib/crypto/c_src/hash.c, EVP_sha1 path.
            // `-type sha1() :: sha.` -- crypto.erl:704.
            "sha" | "sha1" => {
                let d = ring_digest::digest(&ring_digest::SHA1_FOR_LEGACY_USE_ONLY, bytes);
                d.as_ref().to_vec()
            }
            // SHA-2 family via sha2 crate (ring only exposes 256 and 512).
            // OTP: lib/crypto/c_src/hash.c, EVP_sha224 path. OTP 24+.
            "sha224" => Sha224::digest(bytes).to_vec(),
            // ring-backed SHA-256.
            // OTP: lib/crypto/c_src/hash.c, EVP_sha256 path.
            "sha256" => {
                let d = ring_digest::digest(&ring_digest::SHA256, bytes);
                d.as_ref().to_vec()
            }
            // SHA-384 via sha2 crate (ring exposes 256/512 only).
            // OTP: lib/crypto/c_src/hash.c, EVP_sha384 path.
            "sha384" => Sha384::digest(bytes).to_vec(),
            // ring-backed SHA-512.
            // OTP: lib/crypto/c_src/hash.c, EVP_sha512 path.
            "sha512" => {
                let d = ring_digest::digest(&ring_digest::SHA512, bytes);
                d.as_ref().to_vec()
            }
            // SHA-512/224 truncation. OTP 24+.
            // OTP: lib/crypto/c_src/hash.c, EVP_sha512_224 path.
            "sha512_224" => Sha512_224::digest(bytes).to_vec(),
            // SHA-512/256 truncation. OTP 24+.
            // OTP: lib/crypto/c_src/hash.c, EVP_sha512_256 path.
            "sha512_256" => Sha512_256::digest(bytes).to_vec(),
            // SHA-3 family via sha3 crate (NIST FIPS 202). OTP 26+.
            // OTP: lib/crypto/c_src/hash.c, EVP_sha3_224 path.
            "sha3_224" => Sha3_224::digest(bytes).to_vec(),
            "sha3_256" => Sha3_256::digest(bytes).to_vec(),
            "sha3_384" => Sha3_384::digest(bytes).to_vec(),
            "sha3_512" => Sha3_512::digest(bytes).to_vec(),
            // RIPEMD-160.
            // OTP: lib/crypto/c_src/hash.c, EVP_ripemd160 path.
            "ripemd160" => Ripemd160::digest(bytes).to_vec(),
            // SM3 (Chinese national standard GM/T 0004-2012). OTP 25+.
            // OTP: lib/crypto/c_src/hash.c, EVP_sm3 path.
            "sm3" => Sm3::digest(bytes).to_vec(),
            // md-5 crate: RustCrypto compatible, same bytes as OpenSSL MD5.
            // OTP: lib/crypto/c_src/hash.c, EVP_md5 path.
            "md5" => {
                use digest::Digest as _;
                Md5::digest(bytes).to_vec()
            }
            // SHAKE128/256 are XOF algorithms -- variable-length output.
            // OTP uses crypto:hash_xof/3 for these; crypto:hash/2 raises notsup.
            // OTP source: lib/crypto/src/crypto.erl, hash_algorithm() type does
            // not include sha3_xof(); those go through hash_xof_algorithm().
            "shake128" | "shake256" => {
                return Err(Exception::error(Term::atom(atom_notsup().clone())));
            }
            // Any other atom: not supported.
            _ => {
                return Err(Exception::error(Term::atom(atom_notsup().clone())));
            }
        },
        _ => {
            // Algorithm is not an atom at all.
            return Err(Exception::error(Term::atom(atom_badarg().clone())));
        }
    };

    Ok(Term(Repr::Binary(digest_bytes)))
}

// ---------------------------------------------------------------------------
// Public BIF body: crypto:hash_xof/3
// ---------------------------------------------------------------------------

/// `crypto:hash_xof(Algorithm, Binary, OutputLength) -> Binary`
///
/// XOF = extendable-output function. Supported algorithms: `shake128`, `shake256`.
///
/// OTP source: `lib/crypto/src/crypto.erl:hash_xof/3`
/// C NIF:      `lib/crypto/c_src/hash.c:hash_xof_nif`
///
/// `OutputLength` is in **bits** (not bytes), matching OTP semantics.
/// The output binary will have `OutputLength / 8` bytes (rounded down).
/// OTP verified: `crypto:hash_xof(shake128, <<"abc">>, 128)` returns 16 bytes.
///
/// Raises `error:badarg` if Data is not a binary or OutputLength is not a
/// non-negative integer.
/// Raises `error:notsup` if Algorithm is not a supported XOF algorithm.
pub(crate) fn bif_hash_xof_3_inner(
    algo: Term,
    data: Term,
    output_length: Term,
) -> Result<Term, Exception> {
    let bytes = extract_binary(&data)?;

    // OutputLength is in BITS (OTP semantics; verified against OTP 28.3).
    // Convert to bytes by dividing by 8 (truncating; odd lengths produce
    // fewer bytes than requested, matching OTP's behaviour for non-multiples-of-8).
    // OTP source: lib/crypto/c_src/hash.c, hash_xof_nif -- the C NIF calls
    // EVP_DigestFinalXOF with length in bytes = Length >> 3.
    let out_len_bits = match output_length.0 {
        Repr::Int(n) if n >= 0 => n as usize,
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let out_len = out_len_bits / 8;

    let digest_bytes: Vec<u8> = match &algo.0 {
        Repr::Atom(a) => match a.atom().as_str() {
            // SHAKE128: security 128 bits; arbitrary output length.
            // OTP: lib/crypto/c_src/hash.c, EVP_shake128 path. OTP 26+.
            "shake128" => {
                use sha3::digest::ExtendableOutput;
                use sha3::digest::Update;
                let mut hasher = Shake128::default();
                Update::update(&mut hasher, bytes);
                hasher.finalize_boxed(out_len).to_vec()
            }
            // SHAKE256: security 256 bits; arbitrary output length.
            // OTP: lib/crypto/c_src/hash.c, EVP_shake256 path. OTP 26+.
            "shake256" => {
                use sha3::digest::ExtendableOutput;
                use sha3::digest::Update;
                let mut hasher = Shake256::default();
                Update::update(&mut hasher, bytes);
                hasher.finalize_boxed(out_len).to_vec()
            }
            // All fixed-length algorithms go through hash/2, not hash_xof/3.
            // Raises notsup for any non-XOF algo passed to hash_xof.
            _ => {
                return Err(Exception::error(Term::atom(atom_notsup().clone())));
            }
        },
        _ => {
            return Err(Exception::error(Term::atom(atom_badarg().clone())));
        }
    };

    Ok(Term(Repr::Binary(digest_bytes)))
}
